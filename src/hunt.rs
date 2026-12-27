//! Busca un texto en todas las tablas de una base.
use crate::{
    db::{Cell, Conn, Res},
    ddl::search_sql,
    schema::{self, TableRef},
    App, S,
};
use serde::Serialize;

/// Filas que se enseñan de cada tabla.
const SHOWN: usize = 20;
/// Letras que rodean a lo encontrado.
const AROUND: usize = 36;

#[derive(Debug, PartialEq, Serialize)]
pub struct Found {
    pub col: String,
    pub before: String,
    pub hit: String,
    pub after: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Row {
    /// Clave de la fila, para abrirla; vacía si la tabla no tiene.
    pub key: Vec<(String, String)>,
    pub found: Vec<Found>,
}

#[derive(Debug, Default, Serialize)]
pub struct Hit {
    pub schema: String,
    pub name: String,
    pub rows: Vec<Row>,
    /// Hay más filas que las que van aquí.
    pub more: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub tables: usize,
    pub stopped: bool,
    /// Tablas que no se pudieron leer, con el motivo.
    pub skipped: Vec<(String, String)>,
}

/// Sin mayúsculas ni acentos, letra por letra: así compara MySQL y las posiciones siguen valiendo.
fn fold(s: &str) -> Vec<char> {
    let one = |c: char| match c {
        'á' | 'à' | 'ä' | 'â' | 'ã' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        c => c,
    };
    s.chars().map(|c| one(c.to_lowercase().next().unwrap_or(c))).collect()
}

/// Trozo del valor alrededor de lo encontrado.
fn around(col: &str, v: &str, needle: &[char]) -> Option<Found> {
    let f = fold(v);
    let at = f.windows(needle.len()).position(|w| w == needle)?;
    let c: Vec<char> = v.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let (a, b) = (at.saturating_sub(AROUND), (at + needle.len() + AROUND).min(c.len()));
    let text = |r: std::ops::Range<usize>| c[r].iter().collect::<String>();
    Some(Found { col: col.into(), before: format!("{}{}", if a > 0 { "…" } else { "" }, text(a..at)), hit: text(at..at + needle.len()), after: format!("{}{}", text(at + needle.len()..b), if b < c.len() { "…" } else { "" }) })
}

pub async fn table(c: &mut Conn, t: &TableRef, cols: &[schema::Column], text: &str) -> Res<Hit> {
    let mut out = Hit { schema: t.schema.clone(), name: t.name.clone(), ..Default::default() };
    let Some(sql) = search_sql(c.engine(), t, cols, text, SHOWN + 1) else { return Ok(out) };
    let r = c.run(&sql, SHOWN + 1).await?;
    out.more = r.rows.len() > SHOWN;
    let needle = fold(text);
    for row in r.rows.iter().take(SHOWN) {
        let val = |i: usize| row[i].text().unwrap_or_default();
        let mut found: Vec<Found> = r.columns.iter().enumerate().filter(|(i, _)| !matches!(row[*i], Cell::Null)).filter_map(|(i, k)| around(&k.name, &val(i), &needle)).collect();
        if found.is_empty() {
            // El servidor las da por iguales con otra regla: se enseña el principio de la fila
            found = r.columns.iter().enumerate().take(2).map(|(i, k)| Found { col: k.name.clone(), before: val(i).chars().take(AROUND * 2).collect(), hit: String::new(), after: String::new() }).collect();
        }
        let key = cols.iter().filter(|x| x.pk).filter_map(|x| r.columns.iter().position(|k| k.name == x.name).map(|i| (x.name.clone(), val(i)))).collect();
        out.rows.push(Row { key, found });
    }
    Ok(out)
}

/// Los resultados van llegando a la ventana con el suceso `hunt`; al final se devuelve el resumen.
#[tauri::command]
pub async fn hunt(app: S<'_>, win: tauri::Window, id: String, job: String, db: String, text: String) -> Res<Summary> {
    let app: &App = &app;
    let ses = app.session(&id).await?;
    let slot = ses.slot(&job).await;
    let r = with!(app, id, db, job, |c| {
        let mut list: Vec<_> = schema::objects(c, &db).await?.into_iter().filter(|o| !o.view).collect();
        // Las pequeñas primero: los resultados empiezan a llegar enseguida
        list.sort_by_key(|o| o.bytes.or(o.rows).unwrap_or(0));
        let all = if c.engine() == crate::db::Engine::Sqlite { None } else { Some(schema::all_columns(c, &db).await?) };
        let mut out = Summary::default();
        for (i, o) in list.iter().enumerate() {
            let t = TableRef { db: db.clone(), schema: o.schema.clone(), name: o.name.clone() };
            let say = |hit: Option<&Hit>| { let _ = tauri::Emitter::emit(&win, "hunt", serde_json::json!({ "job": job, "done": i, "total": list.len(), "name": o.name, "hit": hit })); };
            say(None);
            let r = async {
                let own;
                let cols = match all.as_ref().and_then(|a| a.get(&(o.schema.clone(), o.name.clone()))) {
                    Some(x) => x,
                    None => { own = schema::columns(c, &t).await?; &own }
                };
                table(c, &t, cols, &text).await
            }
            .await;
            if slot.stopped() {
                out.stopped = true;
                break;
            }
            match r {
                Ok(h) if h.rows.is_empty() => {}
                Ok(h) => say(Some(&h)),
                Err(m) if crate::db::lost(&m) => return Err(m),
                Err(m) => out.skipped.push((o.name.clone(), m)),
            }
            out.tables += 1;
        }
        Ok(out)
    });
    ses.close(&job).await;
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::Engine, tests::cfg};

    #[test]
    fn snippets() {
        let f = around("c", "Pedido de JOSÉ Pérez", &fold("josé p")).unwrap();
        assert_eq!((f.before.as_str(), f.hit.as_str(), f.after.as_str()), ("Pedido de ", "JOSÉ P", "érez"));
        let f = around("c", &format!("{}x{}", "a".repeat(99), "b".repeat(99)), &fold("X")).unwrap();
        assert!(f.before.starts_with('…') && f.after.ends_with('…') && f.before.chars().count() == AROUND + 1);
        assert_eq!(around("c", "ab", &fold("abc")), None);
    }

    async fn tour(e: Engine, port: &str, user: &str, db: &str, schema: &str) {
        let p = match std::env::var(port) { Ok(p) => p.parse().unwrap(), _ if e == Engine::Sqlite => 0, _ => return };
        let mut c = Conn::open(&cfg(e, p, user, db), "", "").await.unwrap();
        for q in ["drop table if exists busca", "create table busca(id int primary key, a varchar(90), n int)", "insert into busca values (1, 'La Ñandú 50%', 7), (2, 'otra', 5077), (3, null, 8)"] {
            c.exec(q).await.unwrap();
        }
        let t = TableRef { db: db.into(), schema: schema.into(), name: "busca".into() };
        let cols = schema::columns(&mut c, &t).await.unwrap();
        let r = table(&mut c, &t, &cols, "50").await.unwrap();
        assert_eq!((r.rows.len(), r.rows[1].found[0].col.as_str(), r.rows[1].key[0].1.as_str()), (2, "n", "2"), "{r:?}");
        assert_eq!(table(&mut c, &t, &cols, "50%").await.unwrap().rows.len(), 1);
        assert_eq!(table(&mut c, &t, &cols, "no está'").await.unwrap().rows.len(), 0);
        c.exec("drop table busca").await.unwrap();
    }

    #[tokio::test]
    async fn engines() {
        let f = std::env::temp_dir().join(format!("beavon-{}.db", uuid::Uuid::new_v4()));
        std::fs::File::create(&f).unwrap();
        tour(Engine::Sqlite, "-", "", f.to_str().unwrap(), "").await;
        tour(Engine::Postgres, "CASTORSIN_TEST_PG", "postgres", "postgres", "public").await;
        if let Ok(p) = std::env::var("CASTORSIN_TEST_MYSQL") {
            let mut c = Conn::open(&cfg(Engine::Mysql, p.parse().unwrap(), "root", ""), "", "").await.unwrap();
            c.exec("create database if not exists hunt_t").await.unwrap();
            tour(Engine::Mysql, "CASTORSIN_TEST_MYSQL", "root", "hunt_t", "").await;
            c.exec("drop database hunt_t").await.unwrap();
        }
    }
}
