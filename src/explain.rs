//! Plan de una consulta, como árbol común a los tres motores, y consejos para acelerarla.
//! Analizar nunca escribe: se pide solo el plan, y medir (que sí ejecuta) se limita a lecturas comprobadas y en modo de solo lectura.
use crate::{
    advice::{self, Ctx},
    db::{Conn, Engine, Res},
    ddl::lit,
    split::{keyword, pick, tokens, Kind, Token},
    S,
};
use serde::Serialize;
use serde_json::Value;
use std::{collections::HashMap, sync::atomic::Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Step {
    /// Lectura completa de una tabla.
    Scan,
    Sort,
    Join,
    Limit,
    #[default]
    Other,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Node {
    pub title: String,
    /// Nombre del paso en el motor.
    pub raw: String,
    pub table: String,
    pub info: Vec<String>,
    /// Costo estimado, con lo que hay debajo.
    pub cost: Option<f64>,
    /// Filas estimadas y reales que entrega, sumando sus repeticiones.
    pub rows: Option<f64>,
    pub actual: Option<f64>,
    /// Tiempo real en milisegundos, con lo que hay debajo.
    pub ms: Option<f64>,
    pub loops: Option<f64>,
    /// Parte del total (0 a 1) que corresponde solo a este paso.
    pub share: Option<f64>,
    pub hot: bool,
    pub children: Vec<Node>,
    #[serde(skip)]
    pub own: Option<f64>,
    #[serde(skip)]
    pub step: Step,
    /// Condición con la que filtra o une, tal como la escribe el motor.
    #[serde(skip)]
    pub cond: String,
    /// Tabla real, si el motor la dice; `table` puede ser un alias.
    #[serde(skip)]
    pub real: Option<(String, String)>,
    /// Filas de la tabla que lee en cada pasada, y parte de ellas que se queda.
    #[serde(skip)]
    pub size: Option<f64>,
    #[serde(skip)]
    pub kept: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Explained {
    sql: String,
    measured: bool,
    /// Por qué no se puede medir; vacío si se puede.
    no_measure: Option<String>,
    root: Node,
    advice: Vec<advice::Advice>,
    ms: Option<f64>,
    note: Option<String>,
    raw: String,
}

/// Plan de la sentencia bajo el cursor. Usa una conexión propia de la pestaña: no toca su transacción.
#[tauri::command]
pub async fn explain(app: S<'_>, id: String, tab: String, db: String, sql: String, cursor: Option<usize>, measure: bool) -> Res<Explained> {
    with!(app, id, db, format!("{tab}:explain"), |c| analyze(c, &db, &sql, cursor, measure).await)
}

/// Número entero con puntos de millar.
pub fn n(x: f64) -> String {
    let s = format!("{x:.0}");
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(ch);
    }
    out
}

pub fn stopped(c: &Conn) -> Res<()> {
    match &c.log.stop {
        Some(s) if s.load(Ordering::Relaxed) => Err("Análisis detenido.".into()),
        _ => Ok(()),
    }
}

/// Los tres primeros números de la versión del servidor.
fn version_of(v: &str) -> (u32, u32, u32) {
    let v = v.strip_prefix("5.5.5-").unwrap_or(v); // MariaDB vieja
    let mut p = v.split(|c: char| !c.is_ascii_digit()).map(|x| x.parse().unwrap_or(0));
    (p.next().unwrap_or(0), p.next().unwrap_or(0), p.next().unwrap_or(0))
}

pub(crate) async fn analyze(c: &mut Conn, db: &str, script: &str, cursor: Option<usize>, measure: bool) -> Res<Explained> {
    let e = c.engine();
    let st = pick(e, script, cursor);
    let sql = match st[..] {
        [] => return Err("No hay ninguna sentencia que analizar.".into()),
        [(a, b)] => &script[a..b],
        _ => return Err("Las sentencias se analizan de una en una: deja el cursor en la que quieras, sin seleccionar varias.".into()),
    };
    let kw = keyword(sql);
    let toks = tokens(e, sql);
    if kw == "EXPLAIN" || kw == "ANALYZE" {
        return Err("Escribe la consulta sin EXPLAIN ni ANALYZE: de eso se encarga Analizar.".into());
    }
    if !["SELECT", "WITH", "VALUES", "TABLE", "INSERT", "UPDATE", "DELETE", "REPLACE", "MERGE"].contains(&kw.as_str()) {
        return Err("Solo se pueden analizar consultas SELECT, INSERT, UPDATE y DELETE.".into());
    }
    if e == Engine::Mysql && (sql.contains("/*!") || sql.contains("/*M!")) {
        return Err("La consulta lleva un comentario ejecutable (/*! … */). Quítalo para analizarla.".into());
    }
    let mut version = String::new();
    if e == Engine::Mysql {
        let r = c.texts("SELECT VERSION(), @@sql_mode").await?;
        version = r[0][0].clone().unwrap_or_default();
        let mode = r[0][1].clone().unwrap_or_default();
        // Con estos modos el servidor lee las barras de otra forma y podría ver más de una sentencia
        if sql.contains('\\') && mode.split(',').any(|m| m == "ANSI_QUOTES" || m == "NO_BACKSLASH_ESCAPES") {
            return Err("El modo SQL del servidor cambia el significado de «\\», y no se puede analizar esta consulta con seguridad.".into());
        }
    } else if e == Engine::Postgres {
        c.texts("SET standard_conforming_strings = on").await?;
    }
    let maria = version.contains("MariaDB");
    let v = version_of(&version);
    if e == Engine::Mysql && !maria && v >= (8, 3, 0) {
        c.texts("SET SESSION explain_json_format_version = 1").await?;
    }

    if e == Engine::Mysql && v < if maria { (10, 1, 2) } else { (5, 6, 5) } {
        return Err(format!("{version} no da el plan detallado; hace falta {}.", if maria { "MariaDB 10.1.2" } else { "MySQL 5.6.5" }));
    }

    let writes = writes(&toks);
    let call = calls(c, &toks).await?;
    if let (Engine::Mysql, Some(_), Some(f)) = (e, &writes, &call) {
        // MySQL puede evaluar una subconsulta con funciones al planificar, y una escritura no admite solo lectura
        return Err(format!("La sentencia modifica datos y llama a {f}(). El servidor podría ejecutar esa función al calcular el plan."));
    }
    let no_measure = if let Some(w) = &writes {
        Some(format!("Medir ejecuta la consulta, y esta contiene {w}."))
    } else if let Some(f) = call {
        Some(format!("Medir ejecuta la consulta, y esta llama a {f}(), que podría modificar datos."))
    } else if e == Engine::Mysql && !maria && v < (8, 0, 18) {
        Some(format!("MySQL {version} no puede medir el plan; hace falta la 8.0.18 o posterior."))
    } else {
        None
    };
    if let (true, Some(m)) = (measure, &no_measure) {
        return Err(m.clone());
    }

    // Dentro de una transacción que el servidor rechaza si algo escribe, y que siempre se deshace
    c.texts(match (e, &writes) {
        (Engine::Sqlite, _) => "PRAGMA query_only = ON",
        (Engine::Mysql, None) => "START TRANSACTION READ ONLY",
        (Engine::Postgres, _) => "BEGIN READ ONLY",
        _ => "BEGIN",
    })
    .await?;
    if e == Engine::Sqlite {
        // EXPLAIN no comprueba si otra conexión cambió la estructura; una lectura de verdad, sí
        c.texts("SELECT count(*) FROM sqlite_master").await?;
    }
    let r = plans(c, sql, maria, measure).await;
    if e != Engine::Sqlite {
        let _ = c.texts("ROLLBACK").await;
    }
    stopped(c)?;
    let (est, real, total) = r?;

    let json = |s: &str| serde_json::from_str::<Value>(s).map_err(|x| format!("No se entendió el plan del servidor: {x}"));
    let mut note = None;
    // `shape`: con EXPLAIN ANALYZE de MySQL, las condiciones salen del plan estimado y las filas, del medido
    let (mut root, mut shape) = match (e, &real) {
        (Engine::Postgres, _) => (pg_node(&json(real.as_ref().unwrap_or(&est))?[0]["Plan"], 1.0, 1.0), None),
        (Engine::Mysql, Some(t)) if !maria => (my_tree(t), Some(my_root(&json(&est)?))),
        (Engine::Mysql, _) => (my_root(&json(real.as_ref().unwrap_or(&est))?), None),
        (Engine::Sqlite, _) => {
            note = Some("SQLite no calcula costos: se resalta la lectura completa de la tabla más grande.".to_string());
            (lite_tree(&est), None)
        }
    };
    if let Some(s) = &mut shape {
        let mut seen = HashMap::new();
        measured_scans(&root, &mut seen);
        walk_mut(s, &mut |x| {
            if let (Step::Scan, Some((size, kept))) = (x.step, seen.get(&x.table)) {
                x.size = Some(*size);
                x.kept = Some(*kept);
            }
        });
    }
    let known = advice::aliases(&toks);
    let tables = advice::lookup(c, db, shape.as_ref().unwrap_or(&root), &known).await?;
    if e == Engine::Sqlite {
        walk_mut(&mut root, &mut |x| {
            if let (Step::Scan, Some(s)) = (x.step, tables.get(&x.table).and_then(|t| t.size)) {
                x.size = Some(s);
                x.info.push(format!("Unas {} filas en la tabla", n(s)));
            }
        });
    }
    let cx = Ctx { e, toks: &toks, tables: &tables, measured: measure, maria, new: v >= (8, 0, 0) };
    let advice = advice::advise(&cx, shape.as_ref().unwrap_or(&root), &root);
    if !finish(&mut root, measure, e == Engine::Sqlite) && e == Engine::Mysql {
        note = Some("Este servidor no calcula costos: se resalta el paso que lee más filas.".to_string());
    }
    stopped(c)?;
    let ms = total.or(root.ms).filter(|_| measure);
    Ok(Explained { sql: sql.into(), measured: measure, no_measure, root, advice, ms, note, raw: real.unwrap_or(est) })
}

/// Plan estimado, plan medido y milisegundos totales.
async fn plans(c: &mut Conn, sql: &str, maria: bool, measure: bool) -> Res<(String, Option<String>, Option<f64>)> {
    let text = |r: crate::db::ResultSet| r.rows.iter().filter_map(|r| r[0].text()).collect::<Vec<_>>().join("\n");
    Ok(match c.engine() {
        Engine::Postgres => {
            let how = if measure { "ANALYZE, FORMAT JSON, VERBOSE" } else { "FORMAT JSON, VERBOSE" };
            let t = text(c.run(&format!("EXPLAIN ({how}) {sql}"), 100_000).await?);
            let ms = serde_json::from_str::<Value>(&t).ok().and_then(|v| v[0]["Execution Time"].as_f64());
            (t, None, ms)
        }
        Engine::Mysql => {
            let est = text(c.run(&format!("EXPLAIN FORMAT=JSON {sql}"), 100_000).await?);
            stopped(c)?;
            let how = if maria { "ANALYZE FORMAT=JSON" } else { "EXPLAIN ANALYZE" };
            let real = if measure { Some(text(c.run(&format!("{how} {sql}"), 100_000).await?)) } else { None };
            (est, real, None)
        }
        Engine::Sqlite => {
            let r = c.run(&format!("EXPLAIN QUERY PLAN {sql}"), 100_000).await?;
            let est = r.rows.iter().map(|r| [0, 1, 3].map(|i| r[i].text().unwrap_or_default()).join("\t")).collect::<Vec<_>>().join("\n");
            stopped(c)?;
            let ms = if measure {
                let t = std::time::Instant::now();
                c.run(sql, 0).await?;
                Some(t.elapsed().as_secs_f64() * 1000.0)
            } else {
                None
            };
            (est, None, ms)
        }
    })
}

/// Palabra que convierte la sentencia en una escritura, aunque empiece por WITH o SELECT.
fn writes(toks: &[Token]) -> Option<String> {
    for (i, t) in toks.iter().enumerate() {
        let next = |k: usize, w: &str| toks.get(i + k).is_some_and(|x| x.is(w));
        if i > 0 && toks[i - 1].is(".") {
            continue;
        }
        // REPLACE() e INSERT() son también funciones de texto
        if t.any(&["INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE"]) && !next(1, "(") || t.is("INTO") {
            return Some(t.s.to_uppercase());
        }
        if t.is("NEXT") && next(1, "VALUE") && next(2, "FOR") {
            return Some("NEXT VALUE FOR".into());
        }
    }
    None
}

/// Palabras que pueden ir delante de un paréntesis sin ser funciones.
pub const NOT_FN: [&str; 38] = [
    "IN", "AND", "OR", "NOT", "ON", "WHERE", "SELECT", "VALUES", "EXISTS", "ANY", "ALL", "SOME", "AS", "WHEN", "THEN", "ELSE", "CASE", "BETWEEN", "LIKE", "BY", "HAVING", "FROM", "JOIN", "USING", "UNION", "EXCEPT", "INTERSECT",
    "DISTINCT", "OVER", "FILTER", "WITH", "LIMIT", "OFFSET", "IS", "LATERAL", "MATERIALIZED", "RECURSIVE", "XOR",
];

/// Primera función de la consulta que podría escribir.
pub async fn writer(c: &mut Conn, sql: &str) -> Res<Option<String>> {
    calls(c, &tokens(c.engine(), sql)).await
}

/// Primera función llamada que podría escribir.
async fn calls(c: &mut Conn, toks: &[Token<'_>]) -> Res<Option<String>> {
    let e = c.engine();
    let names: Vec<String> = toks
        .windows(2)
        .filter(|w| w[1].is("(") && !w[0].any(&NOT_FN))
        .filter_map(|w| w[0].name().map(|s| if w[0].kind == Kind::Word { s.to_lowercase() } else { s }))
        .collect();
    if names.is_empty() || e == Engine::Sqlite {
        return Ok(None); // las funciones de SQLite disponibles aquí no escriben
    }
    let list = names.iter().map(|x| lit(e, x)).collect::<Vec<_>>().join(", ");
    if e == Engine::Postgres {
        let q = format!("SELECT proname FROM pg_proc WHERE proname IN ({list}) AND provolatile = 'v' AND NOT (pronamespace = 'pg_catalog'::regnamespace AND proname IN ('random', 'random_normal', 'clock_timestamp', 'timeofday', 'gen_random_uuid', 'uuidv4', 'uuidv7', 'pg_sleep')) LIMIT 1");
        return Ok(c.texts(&q).await?.first().and_then(|r| r[0].clone()));
    }
    if let Some(f) = names.iter().find(|x| ["get_lock", "release_lock", "release_all_locks", "nextval", "setval", "lastval"].contains(&x.to_lowercase().as_str())) {
        return Ok(Some(f.clone()));
    }
    let q = format!("SELECT ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_TYPE = 'FUNCTION' AND ROUTINE_NAME IN ({list}) AND SQL_DATA_ACCESS NOT IN ('NO SQL', 'READS SQL DATA') LIMIT 1");
    if let Some(r) = c.texts(&q).await?.first() {
        return Ok(r[0].clone());
    }
    // Funciones cargadas de una biblioteca; sin permiso para leer la lista no se pueden comprobar
    let r = c.texts(&format!("SELECT name FROM mysql.func WHERE name IN ({list}) LIMIT 1")).await.unwrap_or_default();
    Ok(r.first().and_then(|r| r[0].clone()))
}

// ---------- Planes de cada motor ----------

fn text(v: &Value, k: &str) -> String {
    match &v[k] {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "),
        Value::Number(x) => x.to_string(),
        _ => String::new(),
    }
}
/// MySQL escribe los costos como texto.
fn numb(v: &Value, k: &str) -> Option<f64> {
    v[k].as_f64().or_else(|| v[k].as_str()?.parse().ok())
}

fn pg_node(v: &Value, mult: f64, div: f64) -> Node {
    let raw = text(v, "Node Type");
    let (title, step) = match raw.as_str() {
        "Seq Scan" => ("Lectura completa", Step::Scan),
        "Index Scan" | "Bitmap Index Scan" => ("Búsqueda por índice", Step::Other),
        "Index Only Scan" => ("Lectura solo del índice", Step::Other),
        "Bitmap Heap Scan" => ("Lectura de las filas que señaló el índice", Step::Other),
        "Nested Loop" => ("Unión fila a fila", Step::Join),
        "Hash Join" => ("Unión con tabla en memoria", Step::Join),
        "Merge Join" => ("Unión de listas ordenadas", Step::Join),
        "Hash" => ("Preparar tabla en memoria", Step::Other),
        "Sort" | "Incremental Sort" => ("Ordenar", Step::Sort),
        "Aggregate" => ("Agrupar y calcular", Step::Other),
        "Limit" => ("Quedarse con las primeras filas", Step::Limit),
        "Gather" | "Gather Merge" => ("Reunir procesos en paralelo", Step::Other),
        "Materialize" => ("Guardar filas para reutilizarlas", Step::Other),
        "Memoize" => ("Recordar búsquedas repetidas", Step::Other),
        "Subquery Scan" => ("Leer subconsulta", Step::Other),
        "CTE Scan" => ("Leer consulta WITH", Step::Other),
        "Function Scan" => ("Leer función", Step::Other),
        "Values Scan" => ("Leer valores escritos", Step::Other),
        "Append" | "Merge Append" => ("Juntar resultados", Step::Other),
        "Unique" => ("Quitar repetidas", Step::Other),
        "WindowAgg" => ("Funciones de ventana", Step::Other),
        "Result" => ("Calcular resultado", Step::Other),
        "ModifyTable" => ("Modificar la tabla", Step::Other),
        x => (x, Step::Other),
    };
    let mut x = Node { title: title.into(), step, ..Default::default() };
    x.raw = match raw.as_str() {
        "ModifyTable" => text(v, "Operation"),
        "Aggregate" => format!("{} {raw}", text(v, "Strategy")),
        _ => raw.clone(),
    };
    let name = text(v, "Relation Name");
    x.table = if name.is_empty() { text(v, "CTE Name") } else { text(v, "Alias") };
    if !name.is_empty() {
        x.real = Some((text(v, "Schema"), name));
    }
    for (k, t) in [("Index Name", "Índice"), ("Index Cond", "Busca"), ("Recheck Cond", "Comprueba"), ("Filter", "Filtra"), ("Hash Cond", "Une por"), ("Merge Cond", "Une por"), ("Join Filter", "Une por"), ("Sort Key", "Ordena por"), ("Group Key", "Agrupa por"), ("Function Name", "Función"), ("Subplan Name", "Subconsulta")] {
        let s = text(v, k);
        if !s.is_empty() {
            x.info.push(format!("{t}: {s}"));
        }
    }
    x.cond = ["Filter", "Hash Cond", "Join Filter", "Merge Cond"].iter().map(|k| text(v, k)).find(|s| !s.is_empty()).unwrap_or_default();
    let est = v["Plan Rows"].as_f64();
    x.cost = v["Total Cost"].as_f64().map(|c| c * mult);
    x.rows = est.map(|r| r * mult);
    if let Some(l) = v["Actual Loops"].as_f64() {
        let (rows, removed) = (v["Actual Rows"].as_f64().unwrap_or(0.0), v["Rows Removed by Filter"].as_f64().unwrap_or(0.0));
        x.loops = Some(l);
        x.rows = est.map(|r| r * l);
        x.actual = Some(rows * l);
        x.ms = v["Actual Total Time"].as_f64().map(|t| t * l / div);
        if l == 0.0 {
            x.info.push("No llegó a ejecutarse".into());
        } else if removed > 0.0 {
            x.info.push(format!("Descarta {} filas", n(removed * l)));
        }
        if rows + removed > 0.0 {
            x.kept = Some(rows / (rows + removed));
        }
    }
    if v["Sort Space Type"] == "Disk" {
        x.info.push(format!("Ordenó en disco ({} kB)", n(numb(v, "Sort Space Used").unwrap_or(0.0))));
    }
    // Los procesos en paralelo suman sus tiempos; se reparte para acercarse al tiempo de reloj
    let div = if raw.starts_with("Gather") { div * (v["Workers Launched"].as_f64().unwrap_or(0.0) + 1.0) } else { div };
    let mut outer = 1.0;
    for (i, k) in v["Plans"].as_array().into_iter().flatten().enumerate() {
        // El costo del lado interior es por vuelta: se multiplica por las filas del exterior
        let m = if raw == "Nested Loop" && i == 1 { mult * f64::max(outer, 1.0) } else { mult };
        let mut kid = pg_node(k, m, div);
        outer = k["Plan Rows"].as_f64().unwrap_or(1.0);
        if let (Some(a), Some(b), true) = (kid.cost, x.cost, raw != "Limit") {
            kid.cost = Some(a.min(b));
        }
        x.children.push(kid);
    }
    x
}

fn my_root(v: &Value) -> Node {
    let b = &v["query_block"];
    let mut root = Node { title: "Resultado".into(), raw: "query_block".into(), ..Default::default() };
    my_walk(b, &mut root.children);
    let msg = text(b, "message");
    if !msg.is_empty() {
        root.info.push(msg);
    }
    root.cost = numb(&b["cost_info"], "query_cost").or(numb(b, "cost"));
    root.ms = numb(b, "r_total_time_ms");
    root
}

/// Recorre el plan JSON de MySQL o MariaDB; las claves que no describen un paso se atraviesan.
fn my_walk(v: &Value, out: &mut Vec<Node>) {
    let Some(o) = v.as_object() else {
        for x in v.as_array().into_iter().flatten() {
            my_walk(x, out);
        }
        return;
    };
    for (k, x) in o {
        let title = match k.as_str() {
            "table" => {
                out.push(my_table(x));
                continue;
            }
            "ordering_operation" if x["using_filesort"] != true => {
                my_walk(x, out);
                if let Some(l) = out.last_mut() {
                    l.info.push("Ya sale ordenado por el índice".into());
                }
                continue;
            }
            "nested_loop" => "Unión fila a fila",
            "ordering_operation" | "filesort" => "Ordenar",
            "grouping_operation" => "Agrupar y calcular",
            "duplicates_removal" => "Quitar repetidas",
            "windowing" | "window_functions_computation" => "Funciones de ventana",
            "temporary_table" => "Guardar en tabla temporal",
            "union_result" | "recursive_union" => "Juntar resultados (UNION)",
            "materialized_from_subquery" | "materialized" => "Guardar la subconsulta",
            "expression_cache" => "Recordar subconsultas repetidas",
            k if k == "subqueries" || k.ends_with("_subqueries") => "Subconsulta",
            _ => {
                my_walk(x, out);
                continue;
            }
        };
        let mut kids = vec![];
        my_walk(if k == "union_result" { &x["query_specifications"] } else { x }, &mut kids);
        if k == "nested_loop" && kids.len() == 1 {
            out.extend(kids);
            continue;
        }
        let mut y = Node { title: title.into(), raw: k.clone(), children: kids, own: numb(&x["cost_info"], "sort_cost"), actual: numb(x, "r_output_rows"), ..Default::default() };
        y.step = match title {
            "Ordenar" => Step::Sort,
            "Unión fila a fila" => Step::Join,
            _ => Step::Other,
        };
        if x["using_temporary_table"] == true {
            y.info.push("Usa una tabla temporal".into());
        }
        let key = text(x, "sort_key");
        if !key.is_empty() {
            y.info.push(format!("Ordena por: {key}"));
        }
        // El tiempo de filesort puede incluir o no el de lo que ordena
        y.ms = numb(x, "r_total_time_ms").map(|t| t.max(y.children.iter().filter_map(|c| c.ms).sum()));
        out.push(y);
    }
}

fn my_table(v: &Value) -> Node {
    let access = text(v, "access_type");
    let (title, step) = match access.as_str() {
        "ALL" => ("Lectura completa", Step::Scan),
        "index" => ("Lectura completa del índice", Step::Other),
        "range" => ("Búsqueda por rango en el índice", Step::Other),
        "const" | "system" => ("Lectura de una sola fila", Step::Other),
        "index_merge" => ("Combinar varios índices", Step::Other),
        "fulltext" => ("Búsqueda de texto completo", Step::Other),
        "" => ("Sin leer tablas", Step::Other),
        _ => ("Búsqueda por índice", Step::Other),
    };
    let mut x = Node { title: title.into(), raw: access, step, table: text(v, "table_name"), cond: text(v, "attached_condition"), ..Default::default() };
    for (k, t) in [("key", "Índice"), ("ref", "Busca con"), ("attached_condition", "Filtra"), ("using_join_buffer", "Une en memoria"), ("message", "Motivo")] {
        let s = text(v, k);
        if !s.is_empty() {
            x.info.push(format!("{t}: {s}"));
        }
    }
    if v["using_index"] == true {
        x.info.push("Le basta el índice, sin leer la tabla".into());
    }
    if v["insert"] == true || v["update"] == true || v["delete"] == true {
        x.title = "Modificar la tabla".into();
        if v["insert"] == true {
            x.step = Step::Other;
        }
    }
    let part = |k: &str| numb(v, k).map(|p| p / 100.0);
    x.kept = part("r_filtered").or(part("filtered"));
    if let Some(l) = v["r_loops"].as_f64() {
        let read = v["r_rows"].as_f64().unwrap_or(0.0);
        x.loops = Some(l);
        x.size = Some(read);
        x.actual = Some(read * l * x.kept.unwrap_or(1.0));
        x.rows = numb(v, "rows").map(|r| r * l * part("filtered").unwrap_or(1.0));
        x.ms = Some(["r_table_time_ms", "r_other_time_ms"].iter().filter_map(|k| numb(v, k)).sum::<f64>()).filter(|t| *t > 0.0).or(numb(v, "r_total_time_ms"));
        x.info.push(format!("Lee {} filas", n(read * l)));
    } else {
        x.size = numb(v, "rows_examined_per_scan").or(numb(v, "rows"));
        x.rows = numb(v, "rows_produced_per_join").or(x.size.map(|s| s * numb(v, "loops").unwrap_or(1.0) * x.kept.unwrap_or(1.0)));
        if let Some(s) = x.size {
            x.info.push(format!("Lee unas {} filas{}", n(s), if step == Step::Scan { "" } else { " por búsqueda" }));
        }
    }
    let c = &v["cost_info"];
    x.own = match (numb(c, "read_cost"), numb(c, "eval_cost")) {
        (Some(a), Some(b)) => Some(a + b),
        _ => numb(v, "cost"),
    };
    // Una tabla derivada lleva dentro su propio plan
    for k in ["materialized_from_subquery", "materialized"] {
        if v[k].is_object() {
            my_walk(&serde_json::json!({ k: v[k] }), &mut x.children);
        }
    }
    x
}

/// Árbol de texto de EXPLAIN ANALYZE de MySQL: un paso por línea y cuatro espacios por nivel.
fn my_tree(s: &str) -> Node {
    let mut lines: Vec<String> = vec![];
    for l in s.lines() {
        // Un texto de la consulta puede contener saltos de línea
        match lines.last_mut() {
            Some(p) if !l.trim_start().starts_with("-> ") => *p += &format!(" {}", l.trim()),
            _ => lines.push(l.into()),
        }
    }
    fn fold(stack: &mut Vec<(usize, Node)>, depth: usize) {
        while stack.len() > 1 && stack.last().unwrap().0 >= depth {
            let k = stack.pop().unwrap().1;
            stack.last_mut().unwrap().1.children.push(k);
        }
    }
    let mut stack: Vec<(usize, Node)> = vec![];
    for l in lines.iter().filter(|l| l.contains("-> ")) {
        let depth = l.len() - l.trim_start().len();
        fold(&mut stack, depth);
        stack.push((depth, my_line(l.trim_start().trim_start_matches("-> "))));
    }
    fold(&mut stack, 0);
    stack.into_iter().next().map(|x| x.1).unwrap_or_default()
}

fn my_line(l: &str) -> Node {
    let cut = [" (cost=", " (actual time=", " (never executed)"].iter().filter_map(|k| l.rfind(k)).min().unwrap_or(l.len());
    let (what, stats) = (l[..cut].trim(), &l[cut..]);
    let last = |s: String| s.rsplit("..").next().and_then(|x| x.parse::<f64>().ok());
    let grab = |s: &str, k: &str| s.split_once(k).map(|x| x.1.split([' ', ')']).next().unwrap_or("").to_string());
    let (est, act) = stats.split_once("(actual").unwrap_or((stats, ""));
    let starts = |k: &[&str]| k.iter().any(|k| what.starts_with(k));
    let (title, step) = match () {
        _ if starts(&["Table scan on <"]) => ("Leer tabla temporal", Step::Other),
        _ if starts(&["Table scan"]) => ("Lectura completa", Step::Scan),
        _ if starts(&["Index scan", "Covering index scan"]) => ("Lectura completa del índice", Step::Other),
        _ if starts(&["Index range scan", "Covering index range scan"]) => ("Búsqueda por rango en el índice", Step::Other),
        _ if starts(&["Filter"]) => ("Filtrar", Step::Other),
        _ if starts(&["Sort"]) => ("Ordenar", Step::Sort),
        _ if starts(&["Limit"]) => ("Quedarse con las primeras filas", Step::Limit),
        _ if starts(&["Nested loop"]) => ("Unión fila a fila", Step::Join),
        _ if what.contains("index lookup") || starts(&["Index lookup"]) => ("Búsqueda por índice", Step::Other),
        _ if what.contains("hash join") => ("Unión con tabla en memoria", Step::Join),
        _ if starts(&["Hash"]) => ("Preparar tabla en memoria", Step::Other),
        _ if starts(&["Aggregate", "Group"]) => ("Agrupar y calcular", Step::Other),
        _ if starts(&["Materialize", "Temporary table"]) => ("Guardar en tabla temporal", Step::Other),
        _ if starts(&["Window"]) => ("Funciones de ventana", Step::Other),
        _ if starts(&["Stream"]) => ("Entregar filas", Step::Other),
        _ if starts(&["Append", "Union"]) => ("Juntar resultados", Step::Other),
        _ if starts(&["Select #"]) => ("Subconsulta", Step::Other),
        _ if starts(&["Rows fetched before execution"]) => ("Fila leída al preparar la consulta", Step::Other),
        _ if starts(&["Zero rows"]) => ("Sin filas", Step::Other),
        _ => (what, Step::Other),
    };
    let mut x = Node { title: title.into(), step, raw: what.into(), ..Default::default() };
    if title != what {
        x.info.push(what.into());
    }
    if let Some((_, t)) = what.split_once(" on ").filter(|_| !starts(&["Filter", "Sort", "Nested", "Aggregate", "Group"])) {
        x.table = t.split_whitespace().next().filter(|t| !t.starts_with('<')).unwrap_or("").trim_matches('`').into();
    }
    x.cost = grab(est, "cost=").and_then(last);
    x.rows = grab(est, "rows=").and_then(|s| s.parse().ok());
    if act.is_empty() {
        x.info.push("No llegó a ejecutarse".into());
        return x;
    }
    let l = grab(act, "loops=").and_then(|s| s.parse().ok()).unwrap_or(1.0);
    x.loops = Some(l);
    x.actual = grab(act, "rows=").and_then(|s| s.parse::<f64>().ok()).map(|r| r * l);
    x.ms = grab(act, "time=").and_then(last).map(|t| t * l);
    x.rows = x.rows.map(|r| r * l);
    x.cost = x.cost.map(|c| c * l);
    x
}

/// Filas leídas por pasada y parte que queda tras el filtro, por alias, en un árbol medido de MySQL.
fn measured_scans(x: &Node, out: &mut HashMap<String, (f64, f64)>) {
    for k in &x.children {
        if let (Step::Scan, Some(read)) = (k.step, k.actual.filter(|r| *r > 0.0)) {
            let kept = if x.title == "Filtrar" { x.actual.unwrap_or(read) } else { read };
            out.insert(k.table.clone(), (read / k.loops.unwrap_or(1.0).max(1.0), kept / read));
        }
        measured_scans(k, out);
    }
}

/// Filas «id, padre, texto» de EXPLAIN QUERY PLAN.
fn lite_tree(s: &str) -> Node {
    let rows: Vec<Vec<&str>> = s.lines().map(|l| l.splitn(3, '\t').collect()).filter(|v: &Vec<&str>| v.len() == 3).collect();
    fn kids(rows: &[Vec<&str>], parent: &str) -> Vec<Node> {
        rows.iter().filter(|r| r[1] == parent && r[0] != parent).map(|r| Node { children: kids(rows, r[0]), ..lite_line(r[2]) }).collect()
    }
    Node { title: "Resultado".into(), raw: "QUERY PLAN".into(), children: kids(&rows, "0"), ..Default::default() }
}

fn lite_line(d: &str) -> Node {
    let w: Vec<&str> = d.split_whitespace().collect();
    // Hasta la 3.36: «SCAN TABLE clientes AS c»
    let i = if w.get(1) == Some(&"TABLE") { 2 } else { 1 };
    let name = if w.get(i + 1) == Some(&"AS") { w.get(i + 2) } else { w.get(i) }.map(|s| s.to_string()).unwrap_or_default();
    let (title, step) = match w.first().copied().unwrap_or("") {
        "SCAN" if d == "SCAN CONSTANT ROW" || d.contains("SUBQUERY") || name.starts_with('(') => ("Leer resultado intermedio", Step::Other),
        "SCAN" if d.contains(" USING ") => ("Lectura completa del índice", Step::Other),
        "SCAN" => ("Lectura completa", Step::Scan),
        "SEARCH" if d.contains("AUTOMATIC") => ("Búsqueda con un índice temporal", Step::Other),
        "SEARCH" => ("Búsqueda por índice", Step::Other),
        "USE" if d.contains("ORDER BY") => ("Ordenar", Step::Sort),
        "USE" if d.contains("GROUP BY") => ("Agrupar", Step::Other),
        "USE" => ("Quitar repetidas", Step::Other),
        "MATERIALIZE" | "CO-ROUTINE" => ("Preparar subconsulta", Step::Other),
        "COMPOUND" | "MERGE" | "UNION" | "LEFT-MOST" => ("Juntar resultados", Step::Other),
        _ if d.contains("SUBQUERY") => ("Subconsulta", Step::Other),
        _ => (d, Step::Other),
    };
    let table = if title.starts_with("Lectura") || title.starts_with("Búsqueda") { name } else { String::new() };
    Node { title: title.into(), step, table, raw: d.into(), info: vec![d.into()], ..Default::default() }
}

pub fn walk<'a>(x: &'a Node, f: &mut dyn FnMut(&'a Node)) {
    f(x);
    x.children.iter().for_each(|k| walk(k, f));
}
fn walk_mut(x: &mut Node, f: &mut dyn FnMut(&mut Node)) {
    f(x);
    x.children.iter_mut().for_each(|k| walk_mut(k, f));
}

/// Completa costos y reparte el total entre los pasos; el mayor queda resaltado.
/// Reparte costos o tiempos y resalta el paso más caro. Falso si el motor no da costos y se resalta por filas.
fn finish(root: &mut Node, measured: bool, lite: bool) -> bool {
    fn own(x: &mut Node, measured: bool) {
        let mut sum = 0.0;
        for k in &mut x.children {
            own(k, measured);
            sum += if measured { k.ms } else { k.cost }.unwrap_or(0.0);
        }
        let some = (sum > 0.0).then_some(sum);
        if measured {
            // Un paso sin tiempo propio vale lo que haya debajo
            x.ms = x.ms.or(some);
            x.own = x.ms.map(|t| f64::max(t - sum, 0.0));
        } else if let Some(o) = x.own {
            x.cost = x.cost.or(Some(o + sum));
        } else {
            x.cost = x.cost.or(some);
            x.own = x.cost.map(|c| f64::max(c - sum, 0.0));
        }
    }
    if lite {
        walk_mut(root, &mut |x| x.own = (x.step == Step::Scan).then_some(x.size.unwrap_or(0.0)));
    } else {
        own(root, measured);
    }
    let mut some = false;
    walk(root, &mut |x| some |= x.own.is_some_and(|o| o > 0.0));
    // MySQL 5.6 y MariaDB antigua no calculan costos
    let lite = lite || !some;
    if !some {
        walk_mut(root, &mut |x| x.own = x.size.or(x.rows));
    }
    let (mut total, mut top) = (0.0, 0.0);
    walk(root, &mut |x| {
        let o = x.own.unwrap_or(0.0);
        total += o;
        top = f64::max(top, o);
    });
    let mut done = top <= 0.0;
    walk_mut(root, &mut |x| {
        if total > 0.0 && !lite {
            x.share = x.own.map(|o| o / total);
        }
        if !done && x.own == Some(top) {
            x.hot = true;
            done = true;
        }
    });
    some
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Config, Session};

    fn session(engine: &str, port: u16, user: &str, first: &str) -> Session {
        Session::new(serde_json::from_value::<Config>(serde_json::json!({"name": "t", "engine": engine, "host": "127.0.0.1", "port": port, "user": user, "database": first})).unwrap(), String::new())
    }
    async fn one(c: &mut Conn, q: &str) -> String {
        c.texts(q).await.unwrap()[0][0].clone().unwrap_or_default()
    }
    fn find<'a>(x: &'a Node, f: &dyn Fn(&Node) -> bool) -> Option<&'a Node> {
        if f(x) { Some(x) } else { x.children.iter().find_map(|k| find(k, f)) }
    }
    fn wanted(x: &Explained) -> Vec<Vec<String>> {
        x.advice.iter().filter_map(|a| a.index.as_ref().map(|i| i.columns.clone())).collect()
    }

    #[test]
    fn spots_writes() {
        let w = |s: &str| writes(&tokens(Engine::Postgres, s));
        for s in ["with x as (delete from t returning *) select * from x", "select * into b from a", "with a as (select 1) insert into t select * from a", "select * from t for update"] {
            assert!(w(s).is_some(), "{s}");
        }
        for s in ["select replace(a, 'delete', 'update') from t -- insert", "select \"update\", t.delete from t", "select $$ delete $$"] {
            assert_eq!(w(s), None, "{s}");
        }
    }

    #[test]
    fn reads_the_mysql_tree() {
        let x = my_tree("-> Limit: 5 row(s)  (actual time=4.51..4.51 rows=5 loops=1)\n    -> Nested loop inner join  (cost=1350 rows=300) (actual time=0.0618..3.61 rows=737 loops=1)\n        -> Table scan on p  (cost=300 rows=3000) (actual time=0.0396..0.628 rows=3000 loops=1)\n        -> Filter: (c.ciudad = 'a\n -b')  (cost=0.25 rows=0.1) (actual time=894e-6..911e-6 rows=0.246 loops=3000)\n            -> Single-row index lookup on c using PRIMARY (id=p.cliente_id)  (cost=0.25 rows=1) (never executed)\n");
        let j = &x.children[0];
        assert_eq!((j.children.len(), j.children[0].table.as_str(), j.children[0].rows), (2, "p", Some(3000.0)));
        assert_eq!(j.children[1].actual.unwrap().round(), 738.0);
        assert_eq!((j.children[1].children[0].table.as_str(), j.children[1].children[0].ms), ("c", None));
    }

    /// Mismo recorrido en todos los motores. `c` ya está en una base vacía.
    async fn tour(c: &mut Conn, db: &str) {
        let e = c.engine();
        let seq = if e == Engine::Mysql { "SELECT a.d + 10*b.d + 100*c.d + 1000*f.d + 1 AS n FROM dig a, dig b, dig c, dig f" } else { "WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < 10000) SELECT n FROM s" };
        for s in [
            "CREATE TABLE dig (d int)", "INSERT INTO dig VALUES (0),(1),(2),(3),(4),(5),(6),(7),(8),(9)",
            "CREATE TABLE cliente (id int PRIMARY KEY, nombre varchar(40), ciudad varchar(40), alta date)", "CREATE TABLE pedido (id int PRIMARY KEY, cliente_id int, total int)",
            &format!("INSERT INTO cliente SELECT n, concat('c', n), concat('ciudad', n % 100), '2026-01-01' FROM ({seq}) q"),
            &format!("INSERT INTO pedido SELECT n, n % 5000, n % 7 FROM ({seq}) q"),
        ] {
            c.exec(&if e == Engine::Sqlite { s.replace("concat('c', n)", "'c' || n").replace("concat('ciudad', n % 100)", "'ciudad' || (n % 100)") } else { s.to_string() }).await.unwrap_or_else(|m| panic!("{s}: {m}"));
        }
        for t in ["cliente", "pedido"] {
            c.texts(&if e == Engine::Mysql { format!("ANALYZE TABLE {t}") } else { format!("ANALYZE {t}") }).await.unwrap();
        }
        let q = "SELECT * FROM cliente c WHERE c.ciudad = 'ciudad7'";

        let x = analyze(c, db, &format!("select 1; {q}; select 2"), Some(15), false).await.unwrap();
        assert_eq!(x.sql, q);
        assert!(!x.measured && x.no_measure.is_none(), "{x:?}");
        let hot = find(&x.root, &|n| n.hot).expect("sin paso caro");
        assert_eq!((hot.table.as_str(), hot.title.as_str()), ("c", "Lectura completa"), "{x:#?}");
        assert_eq!(wanted(&x), [["ciudad"]], "{x:#?}");
        assert!(x.advice[0].sql.as_ref().unwrap().starts_with("CREATE INDEX"), "{x:?}");

        // Medido: filas reales, y el mismo consejo
        let x = analyze(c, db, q, None, true).await.unwrap();
        assert!(x.measured && x.ms.is_some());
        if e != Engine::Sqlite {
            assert!(find(&x.root, &|n| n.actual.is_some_and(|a| a.round() == 100.0)).is_some(), "{x:#?}");
            assert!(find(&x.root, &|n| n.hot).is_some());
        }
        assert_eq!(wanted(&x), [["ciudad"]], "{x:#?}");

        // Filtro y orden con LIMIT: un solo índice para las dos cosas
        let x = analyze(c, db, "SELECT * FROM cliente WHERE ciudad = 'ciudad7' ORDER BY nombre LIMIT 3", None, false).await.unwrap();
        assert_eq!(wanted(&x), [["ciudad", "nombre"]], "{x:#?}");
        let x = analyze(c, db, "SELECT * FROM cliente ORDER BY nombre LIMIT 3", None, false).await.unwrap();
        assert_eq!(wanted(&x), [["nombre"]], "{x:#?}");
        // La columna de la unión, sin índice, frente a un solo cliente
        let x = analyze(c, db, "SELECT * FROM cliente c JOIN pedido p ON p.cliente_id = c.id WHERE c.id = 7", None, false).await.unwrap();
        assert_eq!(wanted(&x), [["cliente_id"]], "{x:#?}");
        // Función sobre la columna y LIKE con comodín: consejo sin índice
        let f = if e == Engine::Postgres { "lower(nombre) = 'c7'" } else { "upper(nombre) = 'C7'" };
        for (w, say) in [(f, "aplica"), ("nombre LIKE '%7'", "comodín")] {
            let x = analyze(c, db, &format!("SELECT * FROM cliente WHERE {w}"), None, false).await.unwrap();
            assert!(wanted(&x).is_empty() && x.advice.iter().any(|a| a.text.contains(say)), "{x:#?}");
        }

        // Con el índice propuesto ya no hay lectura completa
        let sql = analyze(c, db, q, None, false).await.unwrap().advice[0].sql.clone().unwrap();
        c.exec("SELECT 1").await.unwrap();
        if e == Engine::Sqlite {
            c.texts("PRAGMA query_only = OFF").await.unwrap();
        }
        c.exec(sql.trim_end_matches(';')).await.unwrap_or_else(|m| panic!("{sql}: {m}"));
        let x = analyze(c, db, q, None, false).await.unwrap();
        assert!(wanted(&x).is_empty() && x.advice[0].kind == "ok", "{x:#?}");

        // Nunca escribe
        let before = one(c, "SELECT count(*) FROM cliente").await;
        for s in ["DELETE FROM cliente WHERE id > 5", "UPDATE cliente SET ciudad = 'x'", "INSERT INTO cliente SELECT id + 20000, nombre, ciudad, alta FROM cliente"] {
            let x = analyze(c, db, s, None, false).await.unwrap_or_else(|m| panic!("{s}: {m}"));
            assert!(x.no_measure.is_some());
            assert!(analyze(c, db, s, None, true).await.is_err());
        }
        for s in ["DROP TABLE cliente", "EXPLAIN ANALYZE DELETE FROM cliente", "SELECT 1; DELETE FROM cliente", "CALL x()"] {
            assert!(analyze(c, db, s, None, false).await.is_err(), "{s}");
        }
        assert_eq!(one(c, "SELECT count(*) FROM cliente").await, before);
        assert_eq!(one(c, "SELECT count(*) FROM cliente WHERE ciudad = 'x'").await, "0");
        // Un error del servidor no deja la conexión a medias
        assert!(analyze(c, db, "SELECT * FROM no_existe", None, false).await.is_err());
        for s in ["SELECT count(*) FROM cliente GROUP BY ciudad UNION SELECT 3", "WITH a AS (SELECT * FROM pedido) SELECT * FROM a WHERE total > 3 AND cliente_id IN (SELECT id FROM cliente WHERE ciudad = 'q')", "SELECT 1"] {
            for m in [false, true] {
                analyze(c, db, s, None, m).await.unwrap_or_else(|m| panic!("{s}: {m}"));
            }
        }
    }

    async fn functions(c: &mut Conn, db: &str) {
        let pg = c.engine() == Engine::Postgres;
        c.exec(if pg { "CREATE FUNCTION fw(a int) RETURNS int LANGUAGE sql AS 'INSERT INTO dig VALUES (99) RETURNING 1'" } else { "CREATE FUNCTION fw(a int) RETURNS int DETERMINISTIC MODIFIES SQL DATA BEGIN INSERT INTO dig VALUES (99); RETURN 1; END" }).await.unwrap();
        c.exec("CREATE VIEW vw AS SELECT fw(1) AS x").await.unwrap();
        for s in ["SELECT fw(1)", "SELECT FW (1)"] {
            let x = analyze(c, db, s, None, false).await;
            assert!(x.map_or(true, |x| x.no_measure.is_some()), "{s}");
            assert!(analyze(c, db, s, None, true).await.unwrap_err().contains("fw"), "{s}");
        }
        // La función va escondida en una vista: la frena la transacción de solo lectura
        assert!(analyze(c, db, "SELECT * FROM vw", None, true).await.is_err());
        let _ = analyze(c, db, "SELECT * FROM cliente WHERE id = (SELECT x FROM vw)", None, false).await;
        assert!(pg || analyze(c, db, "DELETE FROM cliente WHERE id = (SELECT fw(1))", None, false).await.is_err());
        if pg {
            assert!(analyze(c, db, "WITH d AS (DELETE FROM dig RETURNING d) SELECT * FROM d", None, true).await.is_err());
            assert!(analyze(c, db, "SELECT setval('x', 1)", None, true).await.is_err());
        }
        assert_eq!(one(c, "SELECT count(*) FROM dig").await, "10");
    }

    async fn server(engine: &str, port: u16, user: &str, first: &str) {
        let ses = session(engine, port, user, first);
        let slot = ses.slot("root").await;
        let mut root = ses.ready(&slot, first).await.unwrap();
        for s in ["DROP DATABASE IF EXISTS ed_plan", "CREATE DATABASE ed_plan"] {
            root.as_mut().unwrap().0.exec(s).await.unwrap();
        }
        let slot = ses.slot("x").await;
        let mut g = ses.ready(&slot, "ed_plan").await.unwrap();
        let c = &mut g.as_mut().unwrap().0;
        tour(c, "ed_plan").await;
        functions(c, "ed_plan").await;
        *g = None;
        root.as_mut().unwrap().0.exec("DROP DATABASE ed_plan").await.unwrap();
    }
    fn port(k: &str) -> Option<u16> {
        std::env::var(k).ok().and_then(|p| p.parse().ok())
    }

    #[tokio::test]
    async fn plan_sqlite() {
        let f = std::env::temp_dir().join(format!("castorsin-{}.db", uuid::Uuid::new_v4()));
        std::fs::File::create(&f).unwrap();
        let ses = session("sqlite", 0, "", f.to_str().unwrap());
        let slot = ses.slot("x").await;
        let mut g = ses.ready(&slot, "").await.unwrap();
        tour(&mut g.as_mut().unwrap().0, "main").await;
        *g = None;
        let _ = std::fs::remove_file(f);
    }
    #[tokio::test]
    async fn plan_mysql() {
        if let Some(p) = port("CASTORSIN_TEST_MYSQL") {
            server("mysql", p, "root", "").await;
        }
    }
    #[tokio::test]
    async fn plan_mariadb() {
        if let Some(p) = port("CASTORSIN_TEST_MARIA") {
            server("mysql", p, "root", "").await;
        }
    }
    #[tokio::test]
    async fn plan_postgres() {
        if let Some(p) = port("CASTORSIN_TEST_PG") {
            server("postgres", p, "postgres", "postgres").await;
        }
    }

    /// Una conexión marcada como de solo lectura también se puede analizar y medir.
    #[tokio::test]
    async fn works_read_only() {
        for (k, engine, user, first, q) in [("CASTORSIN_TEST_MYSQL", "mysql", "root", "mysql", "SELECT user FROM user"), ("CASTORSIN_TEST_MARIA", "mysql", "root", "mysql", "SELECT name FROM proc"), ("CASTORSIN_TEST_PG", "postgres", "postgres", "postgres", "SELECT relname FROM pg_class")] {
            let Some(p) = port(k) else { continue };
            let mut ses = session(engine, p, user, first);
            ses.cfg.read_only = true;
            let slot = ses.slot("x").await;
            let mut g = ses.ready(&slot, first).await.unwrap();
            for m in [false, true] {
                analyze(&mut g.as_mut().unwrap().0, first, q, None, m).await.unwrap_or_else(|e| panic!("{k} {m}: {e}"));
            }
        }
    }

    /// Detener a mitad de una medición la corta de verdad.
    #[tokio::test]
    async fn cancels() {
        let Some(p) = port("CASTORSIN_TEST_PG") else { return };
        let ses = std::sync::Arc::new(session("postgres", p, "postgres", "postgres"));
        let s2 = ses.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            s2.cancel("t:explain").await.unwrap();
        });
        let slot = ses.slot("t:explain").await;
        let mut g = ses.ready(&slot, "postgres").await.unwrap();
        let t = std::time::Instant::now();
        let r = analyze(&mut g.as_mut().unwrap().0, "postgres", "SELECT pg_sleep(20)", None, true).await;
        assert_eq!(r.unwrap_err(), "Análisis detenido.");
        assert!(t.elapsed().as_secs() < 8);
    }
}
