//! Procedimientos, funciones, triggers, eventos y vistas: lista, código, guardado y llamada.
use crate::{
    db::{Conn, Engine, Res},
    ddl::{ident, lit, qualified},
    meta, routines,
    schema::{self, TableRef},
    split, versions, App, S,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Program {
    /// procedure, function, trigger, event, view o materialized.
    pub kind: String,
    pub schema: String,
    pub name: String,
    /// Tabla de un trigger.
    pub table: String,
    /// PostgreSQL: argumentos tal como los pide DROP.
    pub ident: String,
    /// Lo que distingue a uno de otro en la lista: argumentos o momento.
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub ty: String,
    /// in, out o inout.
    pub mode: String,
    /// Se puede omitir: tiene valor por defecto.
    pub optional: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct Code {
    pub sql: String,
    pub params: Vec<Param>,
    /// Se puede ejecutar por su cuenta: las funciones de trigger, no.
    pub runs: bool,
}

#[derive(Debug, Serialize)]
pub struct Saved {
    pub program: Program,
    pub note: String,
}

fn s(r: &[Option<String>], i: usize) -> String {
    r.get(i).cloned().flatten().unwrap_or_default()
}

impl Program {
    fn place(&self, db: &str) -> TableRef {
        TableRef { db: db.into(), schema: self.schema.clone(), name: self.name.clone() }
    }

    pub fn drop_sql(&self, e: Engine, db: &str) -> String {
        let q = qualified(e, &self.place(db));
        match (e, self.kind.as_str()) {
            (Engine::Postgres, "trigger") => format!("DROP TRIGGER {} ON {}", ident(e, &self.name), qualified(e, &TableRef { name: self.table.clone(), ..self.place(db) })),
            (Engine::Postgres, "procedure" | "function") => format!("DROP {} {q}({})", self.kind.to_uppercase(), self.ident),
            (_, "materialized") => format!("DROP MATERIALIZED VIEW {q}"),
            _ => format!("DROP {} {q}", self.kind.to_uppercase()),
        }
    }
}

const PG_OWN: &str = "n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'";

pub async fn list(c: &mut Conn, db: &str) -> Res<Vec<Program>> {
    let d = lit(Engine::Mysql, db);
    let qs = match c.engine() {
        Engine::Mysql => vec![
            format!("SELECT LOWER(ROUTINE_TYPE), '', ROUTINE_NAME, '', '', '' FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {d} AND ROUTINE_TYPE IN ('PROCEDURE','FUNCTION') ORDER BY ROUTINE_NAME"),
            format!("SELECT 'trigger', '', TRIGGER_NAME, EVENT_OBJECT_TABLE, '', CONCAT(ACTION_TIMING, ' ', EVENT_MANIPULATION) FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {d} ORDER BY TRIGGER_NAME"),
            format!("SELECT 'event', '', EVENT_NAME, '', '', IF(STATUS = 'ENABLED', '', 'desactivado') FROM information_schema.EVENTS WHERE EVENT_SCHEMA = {d} ORDER BY EVENT_NAME"),
        ],
        Engine::Postgres => vec![
            format!("SELECT CASE p.prokind WHEN 'p' THEN 'procedure' ELSE 'function' END, n.nspname, p.proname, '', pg_get_function_identity_arguments(p.oid), coalesce((SELECT string_agg(format_type(t, NULL), ', ' ORDER BY o) FROM unnest(p.proargtypes) WITH ORDINALITY x(t, o)), '') FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE {PG_OWN} AND p.prokind <> 'a' AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e') ORDER BY 2, 3, 6"),
            format!("SELECT 'trigger', n.nspname, t.tgname, k.relname, '', CASE WHEN t.tgtype & 64 > 0 THEN 'INSTEAD OF' WHEN t.tgtype & 2 > 0 THEN 'BEFORE' ELSE 'AFTER' END || CASE WHEN t.tgtype & 4 > 0 THEN ' INSERT' ELSE '' END || CASE WHEN t.tgtype & 16 > 0 THEN ' UPDATE' ELSE '' END || CASE WHEN t.tgtype & 8 > 0 THEN ' DELETE' ELSE '' END || CASE WHEN t.tgtype & 32 > 0 THEN ' TRUNCATE' ELSE '' END FROM pg_trigger t JOIN pg_class k ON k.oid = t.tgrelid JOIN pg_namespace n ON n.oid = k.relnamespace WHERE NOT t.tgisinternal AND {PG_OWN} ORDER BY 2, 3, 4"),
        ],
        Engine::Sqlite => vec!["SELECT 'trigger', '', name, tbl_name, '', '' FROM sqlite_master WHERE type = 'trigger' ORDER BY name".into()],
    };
    Ok(c.catalog(&qs).await?.concat().iter().map(|r| Program { kind: s(r, 0), schema: s(r, 1), name: s(r, 2), table: s(r, 3), ident: s(r, 4), note: s(r, 5) }).collect())
}

fn gone(p: &Program) -> String {
    format!("«{}» ya no existe.", p.name)
}

/// Código sin DEFINER, el DEFINER que llevaba y los ajustes de sesión con los que se creó.
async fn my_source(c: &mut Conn, p: &Program) -> Res<routines::Routine> {
    let e = Engine::Mysql;
    let mut x = match p.kind.as_str() {
        "view" => {
            let sql = s(c.texts(&format!("SHOW CREATE VIEW {}", ident(e, &p.name))).await?.first().ok_or_else(|| gone(p))?, 1);
            let definer = sql.split_once("DEFINER=").and_then(|x| x.1.split_once(" SQL SECURITY")).map(|x| x.0.to_string()).unwrap_or_default();
            // Se quita lo que ya es así por omisión, para que quede solo lo que importa
            let create = schema::mysql_view(sql).replacen("ALGORITHM=UNDEFINED ", "", 1).replacen("SQL SECURITY DEFINER ", "", 1);
            routines::Routine { create, definer, ..Default::default() }
        }
        "trigger" => {
            let r = c.texts(&format!("SHOW CREATE TRIGGER {}", ident(e, &p.name))).await?;
            let r = r.first().ok_or_else(|| gone(p))?;
            let (create, definer) = routines::split_definer(&s(r, 2), "trigger");
            routines::Routine { create, definer, before: vec![format!("SET SESSION sql_mode = {}", lit(e, &s(r, 1)))], ..Default::default() }
        }
        k => {
            let maria = c.maria().await?;
            routines::read(c, k, &p.name, maria).await
        }
    };
    if !x.blocked.is_empty() {
        return Err(format!("No se puede leer «{}»: {}.", p.name, x.blocked));
    }
    (x.kind, x.name) = (p.kind.clone(), p.name.clone());
    Ok(x)
}

async fn pg_oid(c: &mut Conn, p: &Program) -> Res<String> {
    let e = Engine::Postgres;
    let q = format!(
        "SELECT p.oid FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = {} AND p.proname = {} AND pg_get_function_identity_arguments(p.oid) = {}",
        lit(e, &p.schema),
        lit(e, &p.name),
        lit(e, &p.ident)
    );
    c.texts(&q).await?.first().map(|r| s(r, 0)).ok_or_else(|| gone(p))
}

pub async fn code(c: &mut Conn, db: &str, p: &Program) -> Res<Code> {
    let e = c.engine();
    let mut out = Code { runs: matches!(p.kind.as_str(), "procedure" | "function"), ..Default::default() };
    match e {
        Engine::Mysql => {
            out.sql = my_source(c, p).await?.create;
            if out.runs {
                let q = format!("SELECT PARAMETER_NAME, DTD_IDENTIFIER, LOWER(PARAMETER_MODE) FROM information_schema.PARAMETERS WHERE SPECIFIC_SCHEMA = {} AND SPECIFIC_NAME = {} AND ROUTINE_TYPE = {} AND ORDINAL_POSITION > 0 ORDER BY ORDINAL_POSITION", lit(e, db), lit(e, &p.name), lit(e, &p.kind.to_uppercase()));
                out.params = c.texts(&q).await?.iter().map(|r| Param { name: s(r, 0), ty: s(r, 1), mode: Some(s(r, 2)).filter(|m| !m.is_empty()).unwrap_or("in".into()), optional: false }).collect();
            }
        }
        Engine::Postgres if out.runs => {
            let oid = pg_oid(c, p).await?;
            // proallargtypes solo viene relleno si hay parámetros que no son de entrada
            let q = format!(
                "SELECT coalesce(p.proargnames[g.i], ''), format_type((coalesce(p.proallargtypes, p.proargtypes::oid[]))[CASE WHEN p.proallargtypes IS NULL THEN g.i - 1 ELSE g.i END], NULL), coalesce(p.proargmodes[g.i]::text, 'i'), (SELECT count(*) FROM generate_series(1, g.i) h WHERE coalesce(p.proargmodes[h]::text, 'i') IN ('i','b','v')) > p.pronargs - p.pronargdefaults FROM pg_proc p, generate_series(1, coalesce(array_length(p.proallargtypes, 1), p.pronargs::int)) g(i) WHERE p.oid = {oid} ORDER BY g.i"
            );
            let r = c.texts(&format!("SELECT pg_get_functiondef({oid}), format_type(prorettype, NULL) FROM pg_proc WHERE oid = {oid}")).await?;
            let r = r.first().ok_or_else(|| gone(p))?;
            out.sql = s(r, 0).trim_end().into();
            out.runs = !["trigger", "event_trigger"].contains(&s(r, 1).as_str());
            for r in c.texts(&q).await? {
                let mode = match s(&r, 2).as_str() { "o" => "out", "b" => "inout", "t" => continue, _ => "in" };
                // En una función los OUT son el resultado, no algo que se pase
                if mode == "out" && p.kind == "function" {
                    continue;
                }
                out.params.push(Param { name: s(&r, 0), ty: s(&r, 1), mode: mode.into(), optional: s(&r, 3) == "true" });
            }
        }
        Engine::Postgres if p.kind == "trigger" => {
            let r = c.texts(&format!("SELECT CASE WHEN l.lanname IN ('c','internal') THEN '' ELSE pg_get_functiondef(t.tgfoid) END, pg_get_triggerdef(t.oid, true) FROM pg_trigger t JOIN pg_proc p ON p.oid = t.tgfoid JOIN pg_language l ON l.oid = p.prolang WHERE NOT t.tgisinternal AND t.tgname = {} AND t.tgrelid = {}::regclass", lit(e, &p.name), lit(e, &qualified(e, &TableRef { name: p.table.clone(), ..p.place(db) })))).await?;
            let r = r.first().ok_or_else(|| gone(p))?;
            out.sql = [s(r, 0), s(r, 1)].iter().filter(|x| !x.trim().is_empty()).map(|x| format!("{};", x.trim_end())).collect::<Vec<_>>().join("\n\n");
        }
        Engine::Postgres => out.sql = schema::ddl(c, &p.place(db), true, &[]).await?.replacen("CREATE VIEW ", "CREATE OR REPLACE VIEW ", 1),
        Engine::Sqlite => {
            let q = format!("SELECT sql FROM sqlite_master WHERE type = {} AND name = {}", lit(e, &p.kind), lit(e, &p.name));
            out.sql = s(c.texts(&q).await?.first().ok_or_else(|| gone(p))?, 0);
        }
    }
    Ok(out)
}

/// Clase, esquema y nombre de lo que crea una sentencia, y si dice su DEFINER.
fn head(e: Engine, sql: &str) -> Option<(String, String, String, bool)> {
    let t = split::tokens(e, sql);
    if !t.first()?.is("CREATE") {
        return None;
    }
    let at = t.iter().take(24).position(|x| x.any(&["PROCEDURE", "FUNCTION", "TRIGGER", "EVENT", "VIEW"]))?;
    let definer = t[..at].iter().any(|x| x.is("DEFINER")) && !t[..at].windows(2).any(|w| w[0].is("SECURITY") && w[1].is("DEFINER") && t[..at].iter().filter(|x| x.is("DEFINER")).count() == 1);
    let kind = if t[..at].iter().any(|x| x.is("MATERIALIZED")) { "materialized".into() } else { t[at].s.to_lowercase() };
    let mut i = at + 1;
    if t.get(i)?.is("IF") {
        i += 3; // IF NOT EXISTS
    }
    let first = t.get(i)?.name()?;
    Some(match t.get(i + 1) {
        Some(d) if d.is(".") => (kind, first, t.get(i + 2)?.name()?, definer),
        _ => (kind, String::new(), first, definer),
    })
}

/// Sentencias escritas en el editor. En MySQL el cuerpo lleva `;` dentro, así que sin DELIMITER el texto es una sola.
fn statements(e: Engine, sql: &str) -> Vec<String> {
    let delimited = sql.lines().any(|l| l.trim_start().get(..10).is_some_and(|w| w.trim_end().eq_ignore_ascii_case("delimiter")));
    if e == Engine::Mysql && !delimited {
        return vec![sql.trim().trim_end_matches(';').trim_end().into()];
    }
    split::split(e, sql).into_iter().map(|(a, b)| sql[a..b].to_string()).collect()
}

/// `CREATE` con `OR REPLACE`, si no lo lleva ya.
fn replacing(e: Engine, sql: &str) -> String {
    let t = split::tokens(e, sql);
    if t.get(1).is_some_and(|x| x.is("OR")) || t.is_empty() {
        return sql.into();
    }
    let at = t[0].s.as_ptr() as usize - sql.as_ptr() as usize + t[0].s.len();
    format!("{} OR REPLACE{}", &sql[..at], &sql[at..])
}

/// Guarda lo escrito. `old` es lo que se abrió para editar: si el nombre cambia, lo anterior se queda como está.
pub async fn save(c: &mut Conn, db: &str, old: Option<&Program>, sql: &str) -> Res<Saved> {
    let e = c.engine();
    let list = statements(e, sql);
    let main = list.last().map(String::as_str).unwrap_or_default();
    let (kind, schema, name, definer) = head(e, main).ok_or("Escribe una sentencia CREATE con el nombre de lo que quieres guardar.")?;
    if let Some(o) = old.filter(|o| o.kind != kind) {
        return Err(format!("Aquí se edita «{}» y el código crea otra clase de objeto. Para crear uno nuevo usa «Crear».", o.name));
    }
    if !(1..=2).contains(&list.len()) || list.len() == 2 && (e != Engine::Postgres || kind != "trigger" || head(e, &list[0]).is_none_or(|h| h.0 != "function")) {
        return Err("Guarda un solo objeto cada vez: hay varias sentencias. Para ejecutar un script completo usa una consulta.".into());
    }
    let same = old.filter(|o| o.name == name && (schema.is_empty() || o.schema.is_empty() || o.schema == schema || schema == db));
    let mut program = Program { kind: kind.clone(), schema: if e == Engine::Postgres { schema.clone() } else { String::new() }, name: name.clone(), ..Default::default() };
    let mut note = String::new();
    match e {
        Engine::Mysql => note = save_mysql(c, db, same, &kind, main, definer).await?,
        Engine::Sqlite => {
            c.exec("BEGIN").await?;
            let r = async {
                if let Some(o) = same {
                    c.exec(&o.drop_sql(e, db)).await?;
                }
                c.exec(main).await
            }
            .await;
            finish(c, r).await?;
        }
        Engine::Postgres => {
            if program.schema.is_empty() {
                program.schema = same.map(|o| o.schema.clone()).unwrap_or_else(|| "public".into());
            }
            note = save_pg(c, db, same, &list, &mut program).await?;
        }
    }
    if old.is_some() && same.is_none() {
        note = format!("Se creó «{name}». «{}» sigue como estaba.", old.unwrap().name);
    }
    // Lo que dice el servidor: tabla del trigger, argumentos…
    if !matches!(kind.as_str(), "view" | "materialized") {
        let found = self::list(c, db).await?.into_iter().find(|p| p.kind == kind && p.name.eq_ignore_ascii_case(&name) && (e != Engine::Postgres || p.schema == program.schema && (kind == "trigger" || p.ident == program.ident)));
        program = found.unwrap_or(program);
    }
    Ok(Saved { program, note })
}

async fn finish(c: &mut Conn, r: Res<()>) -> Res<()> {
    match r {
        Ok(()) => c.exec("COMMIT").await,
        Err(m) => {
            let _ = c.exec("ROLLBACK").await;
            Err(m)
        }
    }
}

async fn save_mysql(c: &mut Conn, db: &str, same: Option<&Program>, kind: &str, sql: &str, definer: bool) -> Res<String> {
    c.exec(&format!("USE {}", ident(Engine::Mysql, db))).await?;
    let Some(old) = same else {
        c.exec(sql).await?;
        return Ok(String::new());
    };
    let was = my_source(c, old).await?;
    let live = routines::Found { definers: routines::my_definers(c, db).await?, ..Default::default() };
    // Conserva el usuario con cuyos permisos se ejecutaba, salvo que se haya escrito otro
    let with = |create: &str| routines::Routine { create: create.into(), ..was.clone() }.with_definer(&live);
    let (new, warn) = if definer { (sql.to_string(), None) } else if kind == "view" { with(&replacing(Engine::Mysql, sql).replacen("CREATE OR REPLACE ", "CREATE ", 1)) } else { with(sql) };
    if kind == "view" {
        c.exec(&replacing(Engine::Mysql, &new)).await?;
        return Ok(warn.unwrap_or_default());
    }
    for b in &was.before {
        c.exec(b).await?;
    }
    // MySQL no puede deshacer el DROP: si el código nuevo falla se devuelve el anterior
    c.exec(&old.drop_sql(Engine::Mysql, db)).await?;
    if let Err(m) = c.exec(&new).await {
        let back = with(&was.create).0;
        return Err(match c.exec(&back).await {
            Ok(()) => format!("{m} No se guardó: «{}» sigue como estaba.", old.name),
            Err(x) => format!("{m} Además no se pudo devolver la versión anterior ({x}). Puedes recuperarla en «Versiones de la estructura»."),
        });
    }
    Ok(warn.unwrap_or_default())
}

async fn save_pg(c: &mut Conn, db: &str, same: Option<&Program>, list: &[String], p: &mut Program) -> Res<String> {
    let e = Engine::Postgres;
    let main = list.last().unwrap();
    let dropped = "Se borró y se volvió a crear, porque PostgreSQL no permite cambiarlo de otro modo. Si tenía permisos dados a otros usuarios, vuelve a darlos.";
    let routine = matches!(p.kind.as_str(), "procedure" | "function");
    let ids = format!("SELECT p.oid, pg_get_function_identity_arguments(p.oid) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = {} AND p.proname = {}", lit(e, &p.schema), lit(e, &p.name));
    c.exec("BEGIN").await?;
    let r = async {
        let mut note = String::new();
        let Some(old) = same else {
            for x in list {
                c.exec(x).await?;
            }
            return Ok(note);
        };
        match p.kind.as_str() {
            "trigger" => {
                if list.len() == 2 {
                    c.exec(&replacing(e, &list[0])).await?;
                }
                c.exec(&old.drop_sql(e, db)).await?;
                c.exec(main).await?;
            }
            "materialized" => {
                let q = format!("SELECT pg_get_indexdef(indexrelid) FROM pg_index WHERE indrelid = {}::regclass", lit(e, &qualified(e, &old.place(db))));
                let idx = c.texts(&q).await?;
                c.exec(&old.drop_sql(e, db)).await?;
                c.exec(main).await?;
                for i in idx {
                    c.exec(&s(&i, 0)).await?;
                }
                note = dropped.into();
            }
            _ => {
                let was = if routine { c.texts(&ids).await? } else { vec![] };
                c.exec("SAVEPOINT antes").await?;
                match c.exec(&replacing(e, main)).await {
                    Ok(()) => {
                        // Otros argumentos crean otra función: la que se editaba se retira
                        if routine && c.texts(&ids).await?.len() > was.len() {
                            c.exec(&old.drop_sql(e, db)).await?;
                            note = dropped.into();
                        }
                    }
                    // Cambia el resultado, los nombres de los argumentos o las columnas
                    Err(m) if m.contains("[42P13]") || m.contains("[42P16]") => {
                        c.exec("ROLLBACK TO SAVEPOINT antes").await?;
                        c.exec(&old.drop_sql(e, db)).await?;
                        c.exec(main).await?;
                        note = dropped.into();
                    }
                    Err(m) => return Err(m),
                }
            }
        }
        Ok(note)
    }
    .await;
    let r = match r {
        Ok(n) if routine => {
            // La recién escrita es la que lleva la transacción actual
            let q = format!("{ids} ORDER BY p.xmin::text = (txid_current() % 4294967296)::text DESC, p.oid DESC");
            c.texts(&q).await.map(|l| {
                p.ident = l.first().map(|r| s(r, 1)).unwrap_or_default();
                n
            })
        }
        r => r,
    };
    let (note, r) = match r { Ok(n) => (n, Ok(())), Err(m) => (String::new(), Err(m)) };
    finish(c, r).await?;
    Ok(note)
}

/// SQL que ejecuta un procedimiento o una función con esos valores. `None` es NULL; un texto vacío en un parámetro opcional lo omite.
pub fn call_sql(e: Engine, p: &Program, params: &[Param], values: &[Option<String>]) -> String {
    let name = |n: &str| if !n.is_empty() && n.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') && !n.as_bytes()[0].is_ascii_digit() { n.to_string() } else { ident(e, n) };
    let q = if p.schema.is_empty() || p.schema == "public" { name(&p.name) } else { format!("{}.{}", name(&p.schema), name(&p.name)) };
    let val = |i: usize| values.get(i).cloned().flatten().map_or("NULL".into(), |v| lit(e, &v));
    if e == Engine::Mysql {
        let (mut set, mut outs) = (vec![], vec![]);
        let args = params.iter().enumerate().map(|(i, x)| {
            if x.mode == "in" {
                return val(i);
            }
            let v = format!("@{}", name(&x.name));
            set.push(format!("{v} = {}", if x.mode == "out" { "NULL".into() } else { val(i) }));
            outs.push(format!("{v} AS {}", name(&x.name)));
            v
        });
        let args = args.collect::<Vec<_>>().join(", ");
        if p.kind == "function" {
            return format!("SELECT {q}({args}) AS resultado;");
        }
        let before = if set.is_empty() { String::new() } else { format!("SET {};\n", set.join(", ")) };
        let after = if outs.is_empty() { String::new() } else { format!("\nSELECT {};", outs.join(", ")) };
        return format!("{before}CALL {q}({args});{after}");
    }
    let mut skipped = false;
    let mut args = vec![];
    for (i, x) in params.iter().enumerate() {
        if x.optional && values.get(i).cloned().flatten().is_some_and(|v| v.is_empty()) {
            skipped = true;
            continue;
        }
        let v = format!("{}::{}", if x.mode == "out" { "NULL".into() } else { val(i) }, x.ty);
        // Tras saltarse uno, los demás van por su nombre
        args.push(if skipped && !x.name.is_empty() { format!("{} => {v}", name(&x.name)) } else { v });
    }
    format!("{} {q}({});", if p.kind == "procedure" { "CALL" } else { "SELECT * FROM" }, args.join(", "))
}

#[tauri::command]
pub async fn programs(app: S<'_>, id: String, db: String) -> Res<Vec<Program>> {
    again!(with!(app, id, db, meta(&db), |c| list(c, &db).await))
}

#[tauri::command]
pub async fn program_code(app: S<'_>, id: String, db: String, program: Program) -> Res<Code> {
    again!(with!(app, id, db, meta(&db), |c| code(c, &db, &program).await))
}

#[tauri::command]
pub async fn program_save(app: S<'_>, win: tauri::Window, id: String, db: String, old: Option<Program>, sql: String) -> Res<Saved> {
    let app: &App = &app;
    let ses = app.writable(&id).await?;
    let name = old.as_ref().map_or("Antes de crear un objeto".into(), |o| format!("Antes de cambiar «{}»", o.name));
    versions::auto(app, &win, &id, &db, &name).await;
    let key = format!("program:{db}");
    let r = with!(app, id, db, key, |c| save(c, &db, old.as_ref(), &sql).await);
    ses.close(&key).await; // se cambiaron ajustes de su sesión
    r
}

#[tauri::command]
pub fn program_call(engine: Engine, program: Program, params: Vec<Param>, values: Vec<Option<String>>) -> String {
    call_sql(engine, &program, &params, &values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::Session, tests::cfg};

    fn port(k: &str) -> Option<u16> {
        std::env::var(k).ok().map(|p| p.parse().unwrap())
    }
    async fn one(c: &mut Conn, sql: &str) -> String {
        s(&c.texts(sql).await.unwrap()[0], 0)
    }
    async fn find(c: &mut Conn, db: &str, n: &str) -> Program {
        list(c, db).await.unwrap().into_iter().find(|p| p.name == n).unwrap_or_else(|| panic!("falta {n}"))
    }

    #[test]
    fn heads() {
        let h = |e, q: &str| head(e, q).map(|h| (h.0, h.1, h.2, h.3));
        let r = |k: &str, a: &str, n: &str, d| Some((k.to_string(), a.to_string(), n.to_string(), d));
        assert_eq!(h(Engine::Mysql, "CREATE DEFINER=`a b`@`%` PROCEDURE `x``y`(IN a int) BEGIN END"), r("procedure", "", "x`y", true));
        assert_eq!(h(Engine::Mysql, "create or replace sql security definer view d.v as select 1"), r("view", "d", "v", false));
        assert_eq!(h(Engine::Mysql, "create definer=root@localhost sql security definer view v as select 1"), r("view", "", "v", true));
        assert_eq!(h(Engine::Postgres, "CREATE MATERIALIZED VIEW a.\"B\" AS SELECT 1"), r("materialized", "a", "B", false));
        assert_eq!(h(Engine::Sqlite, "-- hola\ncreate trigger if not exists t after insert on x begin select 1; end"), r("trigger", "", "t", false));
        assert_eq!(h(Engine::Mysql, "select 1"), None);
        assert_eq!(statements(Engine::Mysql, "DELIMITER $$\ncreate procedure a() begin select 1; end$$\nDELIMITER ;").len(), 1);
        assert_eq!(replacing(Engine::Postgres, "/* a */ create view v as select 1"), "/* a */ create OR REPLACE view v as select 1");
    }

    #[test]
    fn calls() {
        let p = |k: &str| Program { kind: k.into(), schema: "public".into(), name: "f".into(), ..Default::default() };
        let a = |n: &str, m: &str, o| Param { name: n.into(), ty: "integer".into(), mode: m.into(), optional: o };
        let v = |s: &str| Some(s.to_string());
        assert_eq!(call_sql(Engine::Mysql, &p("procedure"), &[a("a", "in", false), a("b", "out", false)], &[v("O'x"), None]), "SET @b = NULL;\nCALL f('O''x', @b);\nSELECT @b AS b;");
        assert_eq!(call_sql(Engine::Postgres, &p("function"), &[a("a", "in", true), a("B", "in", true)], &[v(""), None]), "SELECT * FROM f(\"B\" => NULL::integer);");
        assert_eq!(call_sql(Engine::Postgres, &p("procedure"), &[a("a", "in", false)], &[v("1")]), "CALL f('1'::integer);");
    }

    #[tokio::test]
    async fn sqlite() {
        let f = std::env::temp_dir().join(format!("beavon-{}.db", uuid::Uuid::new_v4()));
        std::fs::File::create(&f).unwrap();
        let mut c = Conn::open(&cfg(Engine::Sqlite, 0, "", f.to_str().unwrap()), "", "").await.unwrap();
        let c = &mut c;
        c.exec("create table t(a int, b int)").await.unwrap();
        save(c, "main", None, "create trigger g after insert on t begin update t set b = 1 where a = new.a; end;").await.unwrap();
        let p = find(c, "main", "g").await;
        assert_eq!(p.table, "t");
        let q = code(c, "main", &p).await.unwrap().sql;
        assert!(save(c, "main", Some(&p), &q.replace("b = 1", "nada = 1 2")).await.is_err());
        save(c, "main", Some(&p), &q.replace("b = 1", "b = 2")).await.unwrap();
        c.exec("insert into t(a) values (5)").await.unwrap();
        assert_eq!(one(c, "select b from t").await, "2");
        c.exec("create view v as select a from t").await.unwrap();
        let v = Program { kind: "view".into(), name: "v".into(), ..Default::default() };
        save(c, "main", Some(&v), "create view v as select a, b from t").await.unwrap();
        assert_eq!(one(c, "select b from v").await, "2");
    }

    #[tokio::test]
    async fn mysql() {
        let Some(p) = port("CASTORSIN_TEST_MYSQL") else { return };
        let db = "prog_t";
        let ses = Session::new(cfg(Engine::Mysql, p, "root", ""), String::new());
        let slot = ses.slot("a").await;
        let mut g = ses.ready(&slot, "").await.unwrap();
        let c = &mut g.as_mut().unwrap().0;
        for q in ["drop database if exists prog_t", "create database prog_t", "use prog_t", "create table t(a int, b int)"] {
            c.exec(q).await.unwrap();
        }
        let r = save(c, db, None, "CREATE PROCEDURE suma(IN a int, INOUT x int, OUT r int)\nBEGIN\n  SET x = x + 1;\n  SET r = a + x;\nEND;").await.unwrap();
        assert_eq!((r.program.kind.as_str(), r.note.as_str()), ("procedure", ""));
        let k = code(c, db, &r.program).await.unwrap();
        assert!(k.sql.starts_with("CREATE PROCEDURE") && k.runs && k.params.iter().map(|p| p.mode.as_str()).eq(["in", "inout", "out"]), "{k:?}");
        let call = call_sql(Engine::Mysql, &r.program, &k.params, &[Some("2".into()), Some("3".into()), None]);
        let out = crate::run_script(c, &call, None).await.unwrap();
        assert_eq!(out.last().unwrap().rows[0][1].text().as_deref(), Some("6"), "{call} {out:?}");
        // Un código con errores deja el anterior
        let m = save(c, db, Some(&r.program), &k.sql.replace("a + x", "a + + * x")).await.unwrap_err();
        assert!(m.contains("sigue como estaba"), "{m}");
        assert_eq!(code(c, db, &r.program).await.unwrap().sql, k.sql);
        save(c, db, Some(&r.program), &k.sql.replace("a + x", "a * x")).await.unwrap();
        assert!(code(c, db, &r.program).await.unwrap().sql.contains("a * x"));
        // Con otro nombre se crea aparte
        let n = save(c, db, Some(&r.program), &k.sql.replace("suma", "suma2")).await.unwrap();
        assert!(n.note.contains("sigue como estaba") && find(c, db, "suma").await.kind == "procedure");
        save(c, db, None, "CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.b = 1").await.unwrap();
        let t = find(c, db, "g").await;
        assert_eq!((t.table.as_str(), t.note.as_str()), ("t", "BEFORE INSERT"));
        let q = code(c, db, &t).await.unwrap().sql;
        save(c, db, Some(&t), &q.replace("= 1", "= 7")).await.unwrap();
        c.exec("insert into t(a) values (1)").await.unwrap();
        assert_eq!(one(c, "select b from t").await, "7");
        save(c, db, None, "CREATE EVENT ev ON SCHEDULE EVERY 1 DAY DO DELETE FROM t WHERE a = 99").await.unwrap();
        let t = find(c, db, "ev").await;
        let q = code(c, db, &t).await.unwrap().sql;
        save(c, db, Some(&t), &q.replace("1 DAY", "2 DAY")).await.unwrap();
        assert!(code(c, db, &t).await.unwrap().sql.contains("2 DAY"));
        c.exec("create view v as select a from t").await.unwrap();
        let v = Program { kind: "view".into(), name: "v".into(), ..Default::default() };
        let q = code(c, db, &v).await.unwrap().sql;
        assert!(q.starts_with("CREATE OR REPLACE VIEW `v`"), "{q}");
        save(c, db, Some(&v), &q.replace(" from ", ", 5 AS cinco from ")).await.unwrap();
        assert_eq!(one(c, "select cinco from v").await, "5");
        for x in list(c, db).await.unwrap() {
            c.exec(&x.drop_sql(Engine::Mysql, db)).await.unwrap();
        }
        assert!(list(c, db).await.unwrap().is_empty());
        c.exec("drop database prog_t").await.unwrap();
    }

    #[tokio::test]
    async fn postgres() {
        let Some(p) = port("CASTORSIN_TEST_PG") else { return };
        let mut c = Conn::open(&cfg(Engine::Postgres, p, "postgres", "postgres"), "", "").await.unwrap();
        let _ = c.exec("drop database if exists prog_t").await;
        c.exec("create database prog_t").await.unwrap();
        let db = "prog_t";
        let mut c = Conn::open(&cfg(Engine::Postgres, p, "postgres", db), "", "").await.unwrap();
        let c = &mut c;
        c.exec("create table t(a int, b int)").await.unwrap();
        let r = save(c, db, None, "CREATE FUNCTION doble(x int, y int DEFAULT 2) RETURNS int LANGUAGE sql AS $$ SELECT x * y $$;").await.unwrap();
        assert_eq!(r.program.ident, "x integer, y integer");
        let k = code(c, db, &r.program).await.unwrap();
        assert_eq!(k.params.iter().map(|p| p.optional).collect::<Vec<_>>(), [false, true], "{k:?}");
        assert_eq!(one(c, call_sql(Engine::Postgres, &r.program, &k.params, &[Some("4".into()), Some("".into())]).trim_end_matches(';')).await, "8");
        // Otro resultado: se borra y se crea; otros argumentos: la anterior se retira
        let r = save(c, db, Some(&r.program), &k.sql.replace("RETURNS integer", "RETURNS bigint")).await.unwrap();
        assert!(!r.note.is_empty());
        let k = code(c, db, &r.program).await.unwrap();
        let r = save(c, db, Some(&r.program), &k.sql.replace("x integer", "x numeric")).await.unwrap();
        assert_eq!((r.program.ident.as_str(), list(c, db).await.unwrap().len()), ("x numeric, y integer", 1));
        assert!(save(c, db, Some(&r.program), "CREATE FUNCTION doble(x numeric, y int) RETURNS int LANGUAGE sql AS $$ SELECT nada $$").await.is_err());
        assert!(!c.in_tx());
        c.exec("create function ft() returns trigger language plpgsql as $$ begin new.b := 1; return new; end $$").await.unwrap();
        save(c, db, None, "CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW EXECUTE PROCEDURE ft()").await.unwrap();
        let t = find(c, db, "g").await;
        assert_eq!((t.table.as_str(), t.note.as_str()), ("t", "BEFORE INSERT"));
        let q = code(c, db, &t).await.unwrap().sql;
        save(c, db, Some(&t), &q.replace(":= 1", ":= 7")).await.unwrap();
        c.exec("insert into t(a) values (1)").await.unwrap();
        assert_eq!(one(c, "select b from t").await, "7");
        let ft = find(c, db, "ft").await;
        assert!(!code(c, db, &ft).await.unwrap().runs);
        c.exec("create materialized view m as select a from t").await.unwrap();
        c.exec("create unique index mi on m(a)").await.unwrap();
        for (kind, n) in [("materialized", "m"), ("view", "v")] {
            if n == "v" {
                c.exec("create view v as select a, b from t").await.unwrap();
            }
            let v = Program { kind: kind.into(), schema: "public".into(), name: n.into(), ..Default::default() };
            code(c, db, &v).await.unwrap();
            save(c, db, Some(&v), &format!("CREATE {} VIEW {n} AS SELECT a, 5 AS cinco FROM t", if n == "m" { "MATERIALIZED" } else { "" })).await.unwrap();
            assert_eq!(one(c, &format!("select cinco from {n}")).await, "5");
        }
        assert_eq!(one(c, "select count(*) from pg_indexes where indexname = 'mi'").await, "1");
        for x in list(c, db).await.unwrap().into_iter().rev() {
            c.exec(&x.drop_sql(Engine::Postgres, db)).await.unwrap();
        }
    }
}
