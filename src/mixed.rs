//! Comparación entre motores distintos: la estructura de A se traduce al motor de B y los valores se llevan a una forma común.
use crate::{
    compare::{alter, drop_table, text_diff, trigger_drop, trigger_key, view_change, Need, trigger_note, After, model, st, stale, sql_name, uses_lost, Diff, Item, Model, Only, Shape, Side, Skipped, Stmt, Tab, Part},
    db::{hex, unhex, Cell, Conn, Engine, Res},
    ddl::{definition, ident, lit, qualified, Change},
    dialect::{self, Ctx, Done, Tok, T},
    routines::Routine,
    schema::{self, Column, ForeignKey, TableRef},
    sqlite,
    transfer::{statements, translated, Build},
    translate::{self, labels, Enums, Kind},
};
use std::collections::{HashMap, HashSet};
use Kind::*;

type Name = (String, String);
/// Diferencias elegidas de una tabla; `None`: todas.
type Pick<'a> = Option<&'a [(String, String)]>;

fn on(pick: Pick, kind: &str, name: &str) -> bool {
    pick.map_or(true, |l| l.iter().any(|p| p.0 == kind && p.1 == name))
}

/// Tablas de A que faltan en B: (nombre que tendrían en B, nombre en A).
type Fresh<'a> = &'a [(String, Name)];

/// Diferencias de una tabla: las elegidas y las que no.
#[derive(Default)]
struct Found {
    on: Vec<Diff>,
    off: Vec<Diff>,
}

/// Anota la diferencia y dice si se eligió.
fn take(pick: Pick, ds: &mut Found, d: Diff) -> bool {
    let yes = on(pick, &d.kind, &d.name);
    if yes { ds.on.push(d) } else { ds.off.push(d) }
    yes
}

/// Particiones y tablas externas de PostgreSQL: no se comparan por separado.
async fn outside(c: &mut Conn) -> Res<HashSet<Name>> {
    if c.engine() != Engine::Postgres {
        return Ok(HashSet::new());
    }
    let r = c.texts("SELECT n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relispartition OR c.relkind = 'f'").await?;
    Ok(r.into_iter().map(|r| (r[0].clone().unwrap_or_default(), r[1].clone().unwrap_or_default())).collect())
}

/// Tablas comparables de una base.
pub async fn tables(s: &mut Side<'_>) -> Res<Vec<Name>> {
    let odd = outside(s.c).await?;
    Ok(schema::objects(s.c, s.db).await?.into_iter().filter(|o| !o.view).map(|o| (o.schema, o.name)).filter(|t| !odd.contains(t)).collect())
}

fn eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn same_list(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| eq(x, y))
}

pub async fn shape(a: &mut Side<'_>, b: &mut Side<'_>, only: Option<&[Only]>) -> Res<Shape> {
    let (ma, mb) = tokio::join!(model(a), model(b));
    let (ma, mb) = (ma.map_err(|m| format!("Base de datos de origen: {m}"))?, mb.map_err(|m| format!("Base de datos de destino: {m}"))?);
    let (ta, tb) = (tables(a).await?, tables(b).await?);
    let (builds, mut notes) = translated(a, b, &ta, &tb).await?;
    // La traducción inversa dice si una base copiada desde B debe verse así. Sin ella solo se es más estricto
    let back = translated(b, a, &tb, &ta).await.map(|x| x.0).unwrap_or_default();
    let (ena, enb) = (translate::enums(a.c).await?, translate::enums(b.c).await?);
    let e = b.c.engine();
    let fresh: Vec<(String, Name)> = builds.iter().filter(|x| !mb.tables.iter().any(|t| t.schema == x.dst.schema && t.name == x.dst.name)).map(|x| (x.dst.name.clone(), (x.src.schema.clone(), x.src.name.clone()))).collect();
    notes.extend(trigger_note(e, &mb, |n| builds.iter().any(|x| eq(&x.dst.name, n))));
    let mut items = vec![];
    for x in &builds {
        let pick = match only {
            None => None,
            Some(l) => match l.iter().find(|o| o.schema == x.src.schema && o.name == x.src.name) {
                Some(o) => Some(&o.parts[..]),
                None => continue,
            },
        };
        let from = ma.tables.iter().find(|t| t.schema == x.src.schema && t.name == x.src.name).ok_or_else(|| format!("«{}» cambió mientras se comparaba. Vuelve a intentarlo.", x.src.name))?;
        let Some(o) = mb.tables.iter().find(|t| t.schema == x.dst.schema && t.name == x.dst.name) else {
            items.push(new_table(e, x, pick, &fresh)?);
            continue;
        };
        let back = back.iter().find(|y| y.src.schema == o.schema && y.src.name == o.name && y.dst.name == from.name && y.dst.schema == from.schema);
        items.extend(table(a, b, &ma, &mb, x, from, o, back, &ena, &enb, &mut notes, pick, &fresh).await?);
    }
    for o in only.unwrap_or_default() {
        // También si la tabla ya no tiene ninguna diferencia
        if !items.iter().any(|i| i.schema == o.schema && i.name == o.name && o.parts.iter().all(|p| i.diffs.iter().any(|d| d.kind == p.0 && d.name == p.1))) {
            return Err(stale(&o.name));
        }
    }
    for o in mb.tables.iter().filter(|o| only.is_none() && tb.contains(&(o.schema.clone(), o.name.clone())) && !builds.iter().any(|x| x.dst.schema == o.schema && x.dst.name == o.name)) {
        items.push(drop_table(e, o));
    }
    let mut skipped = vec![];
    if only.is_none() {
        let mut x = context(a, b, &ma, &mb, &builds, &items, ena, enb);
        let theirs = (extension(a.c).await?, extension(b.c).await?);
        for w in &builds {
            x.keys.insert(w.src.name.clone(), std::iter::once(&w.pk).filter(|l| !l.is_empty()).chain(w.idx.iter().filter(|i| i.unique).map(|i| &i.columns)).cloned().collect());
        }
        let modes = if a.c.engine() == Engine::Mysql { a.c.texts("SELECT TRIGGER_NAME, SQL_MODE FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE()").await? } else { vec![] };
        let modes = modes.into_iter().map(|r| (r[0].clone().unwrap_or_default(), r[1].clone().unwrap_or_default())).collect();
        let shy = e == Engine::Mysql && b.c.texts("SELECT @@log_bin AND NOT @@log_bin_trust_function_creators").await?[0][0].as_deref() == Some("1");
        for m in [&ma, &mb] {
            notes.extend(m.routines.iter().flat_map(|f| f.notes.clone()));
        }
        programs(&mut x, &ma, &mb, &theirs, &modes, shy, &mut items, &mut skipped);
        for (side, m) in [("a", &ma), ("b", &mb)] {
            skipped.extend(m.enums.iter().map(|t| Skipped { side, kind: "type".into(), schema: String::new(), name: t.0.clone(), why: None }));
        }
    }
    users(e, &mb, &mut items);
    let mut seen = HashSet::new();
    notes.retain(|n| seen.insert(n.clone()));
    // La tabla se nombra como en A, que es de donde se leen sus filas
    let tables = builds.iter().map(|x| (x.src.schema.clone(), x.src.name.clone())).collect();
    Ok(Shape { items, tables, notes, skipped })
}

/// Lo que el traductor de vistas, y de lo que venga después, necesita saber: cada tabla de A con la de B como quedará.
fn context(a: &Side<'_>, b: &Side<'_>, ma: &Model, mb: &Model, builds: &[Build], items: &[Item], ena: Enums, enb: Enums) -> Ctx {
    let mut x = Ctx::new(a.c.engine(), b.c.engine());
    x.dbs = (a.db.into(), b.db.into());
    x.enums = (ena, enb);
    x.there = mb.tables.iter().map(|t| (t.schema.clone(), t.name.clone())).chain(mb.views.iter().map(|v| (v.0.clone(), v.1.clone()))).collect();
    for w in builds {
        let Some(from) = ma.tables.iter().find(|t| t.schema == w.src.schema && t.name == w.src.name) else { continue };
        let now = mb.tables.iter().find(|t| t.schema == w.dst.schema && t.name == w.dst.name);
        let changes = |n: &str| items.iter().any(|i| i.kind == "table" && i.schema == w.src.schema && i.name == w.src.name && i.diffs.iter().any(|d| d.kind == "column" && eq(&d.name, n)));
        let cols: Vec<Column> = w.cols.iter().map(|(c, _)| now.and_then(|o| o.cols.iter().find(|y| y.name == c.name).or_else(|| o.cols.iter().find(|y| eq(&y.name, &c.name)))).filter(|y| !changes(&y.name)).unwrap_or(c).clone()).collect();
        x.table((&w.src.schema, &w.src.name), &from.cols, (&w.dst.schema, &w.dst.name), &cols);
    }
    x
}

/// Vistas que instaló una extensión de PostgreSQL.
async fn extension(c: &mut Conn) -> Res<HashSet<Name>> {
    if c.engine() != Engine::Postgres {
        return Ok(HashSet::new());
    }
    let r = c.texts("SELECT n.nspname, c.relname FROM pg_depend d JOIN pg_class c ON c.oid = d.objid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE d.classid = 'pg_class'::regclass AND d.refclassid = 'pg_extension'::regclass AND d.deptype = 'e'").await?;
    Ok(r.into_iter().map(|r| (r[0].clone().unwrap_or_default(), r[1].clone().unwrap_or_default())).collect())
}

/// Piezas de unas sentencias, también las del cuerpo de una función de PostgreSQL, que va dentro de un texto.
fn pieces(e: Engine, l: &[String]) -> Vec<Tok> {
    let mut out = vec![];
    for s in l {
        let s = dialect::open(e, s);
        let func = e == Engine::Postgres && !s.trim_start().get(..13).is_some_and(|h| eq(h, "CREATE TRIGGE"));
        for t in dialect::lex(e, &s).unwrap_or_default() {
            match &t.t {
                T::Str(body) if func && s[t.at..].starts_with('$') => out.extend(dialect::lex(e, body).unwrap_or_default()),
                _ => out.push(t),
            }
        }
    }
    out
}

fn name(v: &[Tok], i: usize) -> &str {
    match v.get(i).map(|t| &t.t) {
        Some(T::Word(s) | T::Name(s)) => s,
        _ => "",
    }
}
fn is(v: &[Tok], i: usize, l: &[&str]) -> bool {
    matches!(v.get(i).map(|t| &t.t), Some(T::Word(s)) if l.iter().any(|w| eq(s, w)))
}
fn op(v: &[Tok], i: usize, w: &str) -> bool {
    matches!(v.get(i).map(|t| &t.t), Some(T::Op(s)) if s == w)
}
fn same_name(e: Engine, a: &str, b: &str) -> bool {
    if e == Engine::Postgres { a == b } else { eq(a, b) }
}
/// Lo que va delante del nombre de una tabla.
const BEFORE: [&str; 5] = ["FROM", "JOIN", "INTO", "UPDATE", "ON"];

/// Tablas y vistas que usa algo ya traducido, con los campos que toma de cada una. `on`: tabla de un trigger, la de NEW y OLD.
fn uses(e: Engine, v: &[Tok], objs: &[dialect::Obj], on: Option<&Name>, view: bool) -> Vec<(String, String, Vec<String>)> {
    let mut out: Vec<(String, String, Vec<String>)> = vec![];
    let mut alias: Vec<(&str, usize)> = vec![];
    if let Some(t) = on {
        out.push((t.0.clone(), t.1.clone(), vec![]));
        alias.extend([("NEW", 0), ("OLD", 0), ("new", 0), ("old", 0)]);
    }
    for i in 1..v.len() {
        if !(is(v, i - 1, &BEFORE) || op(v, i - 1, "(")) {
            continue;
        }
        let Some((o, end)) = objs.iter().find_map(|o| {
            let end = if o.to.0.is_empty() { i } else if name(v, i) == o.to.0 && op(v, i + 1, ".") { i + 2 } else { return None };
            (same_name(e, name(v, end), &o.to.1) && !op(v, end + 1, ".")).then_some((o, end))
        }) else { continue };
        let at = out.iter().position(|u| u.0 == o.to.0 && u.1 == o.to.1).unwrap_or_else(|| {
            out.push((o.to.0.clone(), o.to.1.clone(), vec![]));
            out.len() - 1
        });
        alias.push((name(v, if is(v, end + 1, &["AS"]) { end + 2 } else { end }), at));
    }
    for (at, u) in out.iter_mut().enumerate() {
        for c in objs.iter().filter(|o| o.to.0 == u.0 && o.to.1 == u.1).flat_map(|o| &o.cols) {
            // Sin tabla delante solo se escribe en un INSERT o un UPDATE, nunca en una vista
            let own = |i: usize| if i > 1 && op(v, i - 1, ".") { alias.iter().any(|a| a.1 == at && !a.0.is_empty() && a.0 == name(v, i - 2)) } else { !view && !op(v, i + 1, ".") && !op(v, i + 1, "(") };
            if (0..v.len()).any(|i| same_name(e, name(v, i), &c.to) && own(i)) {
                u.2.push(c.to.clone());
            }
        }
    }
    out
}

/// Dice si unas piezas llaman a una rutina (`call`) o usan una tabla o vista con ese nombre.
fn mentions(e: Engine, v: &[Tok], what: &str, call: bool) -> bool {
    (1..v.len()).any(|i| {
        let from = if i > 2 && op(v, i - 1, ".") { i - 2 } else { i };
        same_name(e, name(v, i), what) && if call { op(v, i + 1, "(") || is(v, from - 1, &["CALL"]) } else { !op(v, i + 1, ".") && (is(v, from - 1, &BEFORE) || op(v, from - 1, "(") || op(v, from - 1, ",")) }
    })
}

fn trigger_func(r: &Routine) -> bool {
    r.create.contains("\n RETURNS trigger\n")
}

fn routine_key(drop: &str) -> String {
    let (kind, rest) = drop.trim_start_matches("DROP ").split_once(" IF EXISTS ").unwrap_or(("FUNCTION", drop));
    format!("{} {rest}", kind.to_lowercase())
}

/// Anota en lo que se quita de B quién lo usa allí: igualar solo eso lo dejaría roto.
fn users(e: Engine, mb: &Model, items: &mut [Item]) {
    let mut code: Vec<(String, Option<Name>, Vec<Tok>)> = mb.views.iter().map(|v| (format!("view {}", sql_name(e, &v.0, &v.1)), None, pieces(e, std::slice::from_ref(&v.3)))).collect();
    code.extend(mb.triggers.iter().map(|t| (trigger_key(e, &t.schema, &t.table, &t.name), Some((t.schema.clone(), t.table.clone())), pieces(e, &t.create))));
    code.extend(mb.routines.iter().flat_map(|f| &f.list).filter(|r| ["procedure", "function"].contains(&r.kind.as_str()) && !trigger_func(r)).map(|r| (routine_key(&r.drop_sql(e)), None, pieces(e, std::slice::from_ref(&r.create)))));
    for i in items.iter_mut().filter(|i| i.kind != "trigger" && i.kind != "type") {
        let to = i.stmts.iter().find_map(|s| s.after.as_ref()).map_or((i.schema.clone(), i.name.clone()), |t| (t.schema.clone(), t.name.clone()));
        let own = i.stmts.iter().find(|s| !s.key.is_empty()).map_or(String::new(), |s| s.key.clone());
        let gone: Vec<&String> = i.diffs.iter().filter(|d| d.kind == "column" && d.a.is_none()).map(|d| &d.name).collect();
        let hit = |(key, on, v): &&(String, Option<Name>, Vec<Tok>)| {
            let mine = on.as_ref().is_some_and(|t| t.0 == to.0 && same_name(e, &t.1, &to.1));
            match (i.kind, i.status) {
                ("table", "drop") => !mine && mentions(e, v, &to.1, false),
                ("table", "change") => gone.iter().any(|c| (0..v.len()).any(|k| same_name(e, name(v, k), c) && (mine && k > 1 && op(v, k - 1, ".") && ["new", "old"].iter().any(|w| eq(name(v, k - 2), w)) || !op(v, k + 1, "(") && mentions(e, v, &to.1, false)))),
                ("view", "drop") => *key != own && mentions(e, v, &to.1, false),
                (_, "drop") => *key != own && mentions(e, v, i.name.split('(').next().unwrap_or(""), true),
                _ => false,
            }
        };
        let l: Vec<String> = code.iter().filter(hit).map(|c| c.0.clone()).collect();
        // En las tablas, junto a `after`, que dice cuál es
        let at = i.stmts.iter().position(|s| s.after.is_some()).unwrap_or(0);
        if let Some(s) = i.stmts.get_mut(at) {
            s.users = l;
        }
    }
}

/// Quita un trigger de B. En PostgreSQL también su función, si nada más la usa.
fn trigger_gone(e: Engine, mb: &Model, o: &schema::Trigger) -> Vec<Stmt> {
    let mut out = vec![Stmt { undo: o.create.clone(), ..st(0, trigger_drop(e, o)) }, Stmt { phase: 9, key: trigger_key(e, &o.schema, &o.table, &o.name), ..Default::default() }];
    if let Some(f) = func_of(e, mb, o) {
        let drop = f.drop_sql(e);
        out.push(if mb.triggers.iter().filter(|t| t.create[0] == o.create[0]).count() == 1 {
            st(0, drop)
        } else {
            let id = lit(e, &format!("{}()", sql_name(e, &f.schema, &f.name)));
            st(10, format!("DO $x$ BEGIN\n  IF NOT EXISTS (SELECT 1 FROM pg_trigger WHERE tgfoid = to_regprocedure({id})) THEN\n    {drop};\n  END IF;\nEND $x$"))
        });
    }
    out
}

fn func_of<'a>(e: Engine, mb: &'a Model, o: &schema::Trigger) -> Option<&'a Routine> {
    mb.routines.iter().flat_map(|f| &f.list).find(|r| e == Engine::Postgres && r.create == o.create[0])
}

type View = (String, String, bool, String);

/// Vistas, rutinas y triggers de A en el motor de B, y los que sobran allí.
/// `modes`: modo SQL de cada trigger de MySQL. `shy`: el MySQL de destino rechaza las funciones que cambian datos.
#[allow(clippy::too_many_arguments)]
fn programs(x: &mut Ctx, ma: &Model, mb: &Model, own: &(HashSet<Name>, HashSet<Name>), modes: &HashMap<String, String>, shy: bool, items: &mut Vec<Item>, skipped: &mut Vec<Skipped>) {
    let e = x.to;
    let (my, pg) = (e == Engine::Mysql, e == Engine::Postgres);
    let mut skip = |side, kind: &str, schema: &str, name: &str, why: String| skipped.push(Skipped { side, kind: kind.into(), schema: schema.into(), name: name.into(), why: Some(why) });
    let no = |m: &str| format!("No se traduce porque {}.", m.trim_end_matches('.'));
    const HELD: &str = "Se llama como algo del origen que no se traduce, así que no se toca.";
    const EXT: &str = "Es de una extensión.";
    let ours = |own: &HashSet<Name>, v: &View| own.contains(&(v.0.clone(), v.1.clone()));

    let list: Vec<(String, String, String)> = ma.views.iter().filter(|v| !ours(&own.0, v)).map(|v| (v.0.clone(), v.1.clone(), v.3.clone())).collect();
    let none = vec![];
    let ra = ma.routines.as_ref().map_or(&none, |f| &f.list);
    let rb = mb.routines.as_ref().map_or(&none, |f| &f.list);
    // shortcut: los triggers de MySQL con otro modo que el primero se traducen aparte, sin mirar las vueltas entre ellos; si apareciera alguno, `Ctx::programs` tendría que recibir el modo de cada uno
    let mode = |t: &schema::Trigger| modes.get(&t.name).cloned().unwrap_or_default();
    x.mode = ma.triggers.first().map(mode).unwrap_or_default();
    let (ta, odd): (Vec<_>, Vec<_>) = ma.triggers.iter().cloned().partition(|t| mode(t) == x.mode);
    let done = x.programs(&list, ra, &ta);
    let mut triggers: Vec<_> = done.triggers.into_iter().map(|(i, r)| (&ta[i], r)).collect();
    for t in &odd {
        x.mode = mode(t);
        triggers.push((t, x.trigger(t)));
    }

    let show = |n: &[String]| n.iter().map(|n| if n.ends_with('.') { n.clone() } else { format!("{n}.") }).collect::<Vec<_>>().join(" ");
    let mut out: Vec<(Item, Done, Option<Name>)> = vec![];
    let mut fresh: Vec<(Name, Need, String)> = vec![]; // rutinas que B aún no tiene

    // Rutinas
    let kind = |k: &str| if k == "procedure" { "procedure" } else { "function" };
    let (mut seen, mut held, mut keys): (HashSet<usize>, Vec<&str>, HashSet<String>) = (HashSet::new(), vec![], HashSet::new());
    let mut told: HashSet<usize> = HashSet::new();
    for (i, r) in done.routines {
        let f = &ra[i];
        told.insert(i);
        let mut fail = |m: &str| {
            skip("a", &f.kind, &f.schema, &f.title(), no(m));
            held.push(&f.name);
        };
        let d = match r {
            Ok(d) => d,
            Err(m) => {
                fail(&m);
                continue;
            }
        };
        let key = routine_key(&d.drop[0]);
        let to = key.split(' ').next().unwrap_or("").to_string();
        let same: Vec<(usize, &Routine)> = rb.iter().enumerate().filter(|(_, o)| ["procedure", "function"].contains(&o.kind.as_str()) && (pg || o.kind == to) && o.schema == d.to.0 && same_name(e, &o.name, &d.to.1)).collect();
        if same.iter().any(|o| o.1.create.is_empty()) {
            fail("en el destino hay otra con su nombre y no se puede leer su código");
            continue;
        }
        if same.iter().any(|o| trigger_func(o.1)) {
            fail("en el destino su nombre lo tiene la función de un trigger");
            continue;
        }
        if !keys.insert(if pg { key.clone() } else { key.to_lowercase() }) {
            fail("en el destino se llamaría igual que otra");
            continue;
        }
        if let Some(o) = same.iter().find(|o| x.same_program(&d.stmts, std::slice::from_ref(&o.1.create))) {
            seen.insert(o.0);
            continue;
        }
        // Con sobrecargas en PostgreSQL, la que tiene los mismos argumentos
        let args = |s: &str| s.split(", ").map(|t| translate::parse(e, t, &x.enums.1)).collect::<Vec<_>>();
        let mine = d.drop[0].rsplit_once('(').map_or("", |s| s.1.trim_end_matches(')'));
        let old = same.iter().find(|o| pg && args(&o.1.args) == args(mine)).or(same.first().filter(|_| same.len() == 1));
        let mut stmts = vec![];
        let mut note = show(&d.notes);
        let mut undo = vec![];
        if let Some((at, o)) = old {
            seen.insert(*at);
            if pg {
                // Las vistas que la usan se quitan antes y se vuelven a crear
                for v in mb.dependents(&o.schema, &if o.args.is_empty() { format!("{}()", o.name) } else { o.title() }) {
                    let n = sql_name(e, &v.0, &v.1);
                    stmts.push(st(0, format!("DROP {}VIEW IF EXISTS {n} CASCADE", if v.2 { "MATERIALIZED " } else { "" })));
                    stmts.push(Stmt { phase: 8, sql: v.3.clone(), key: format!("view {n}"), weak: true, needs: true, ..Default::default() });
                }
            }
            let was = routine_key(&o.drop_sql(e));
            stmts.push(st(if my { 8 } else { 3 }, o.drop_sql(e)));
            if was != key {
                stmts.push(Stmt { phase: 8, key: was, ..Default::default() });
            }
            undo = o.before.iter().cloned().chain([o.with_definer(mb.routines.as_ref().unwrap()).0]).collect();
            note = format!("{note} Se borra y se vuelve a crear; los permisos dados sobre ella se pierden.").trim().into();
        } else {
            fresh.push(((f.schema.clone(), f.name.clone()), Need::new(kind(&f.kind), &f.schema, &f.title()), key.clone()));
            if mb.routines.as_ref().is_some_and(|b| b.hidden.contains(&to)) {
                note = format!("{note} Tu usuario no ve todas las rutinas del destino: si «{}» ya existe allí, crearla dará un error y no se cambiará.", f.name).trim().into();
            }
        }
        if shy && d.sql.contains("\nMODIFIES SQL DATA") {
            note = format!("El servidor de destino la va a rechazar mientras no se active log_bin_trust_function_creators. {note}");
        }
        stmts.push(Stmt { phase: 8, sql: d.sql.clone(), key, needs: pg, before: d.before.clone(), undo, ..Default::default() });
        let status = if old.is_some() { "change" } else { "add" };
        out.push((Item { kind: kind(&f.kind), schema: f.schema.clone(), name: f.title(), status, diffs: text_diff("sql", "", Some(d.sql.clone()), old.map(|o| o.1.create.clone())), stmts, loses: false, note }, d, None));
    }
    for (_, f) in ra.iter().enumerate().filter(|(i, f)| !told.contains(i) && !ma.triggers.iter().any(|t| t.create[0] == f.create)) {
        skip("a", &f.kind, &f.schema, &f.title(), no("es la función de un trigger y ninguno la usa"));
        held.push(&f.name);
    }
    for (_, f) in rb.iter().enumerate().filter(|(i, _)| !seen.contains(i)) {
        let why = match f.kind.as_str() {
            "event" => no("es un evento programado, que solo existe en MySQL"),
            "sequence" => no("es una secuencia suelta"),
            "procedure" | "function" if trigger_func(f) && mb.triggers.iter().any(|t| t.create[0] == f.create) => continue,
            "procedure" | "function" if f.create.is_empty() => "No se puede leer su código, así que no se toca.".into(),
            "procedure" | "function" if ma.routines.as_ref().is_some_and(|a| a.hidden.contains(&f.kind)) => "No se sabe si existe en el origen, porque ese usuario no ve todas las rutinas.".into(),
            "procedure" | "function" if held.iter().any(|n| eq(n, &f.name)) => HELD.into(),
            // La sustituye la de un trigger nuevo
            "procedure" | "function" if trigger_func(f) && triggers.iter().any(|t| t.1.as_ref().is_ok_and(|d| d.names.iter().any(|n| f.schema == "public" && f.name == format!("{n}_tg")))) => continue,
            "procedure" | "function" => {
                let stmts = vec![Stmt { phase: 10, sql: f.drop_sql(e), key: routine_key(&f.drop_sql(e)), ..Default::default() }];
                items.push(Item { kind: kind(&f.kind), schema: f.schema.clone(), name: f.title(), status: "drop", diffs: text_diff("sql", "", None, Some(f.create.clone())), stmts, loses: false, note: if x.from == Engine::Sqlite { "SQLite no tiene procedimientos ni funciones: que falte en el origen no quiere decir que sobre aquí.".into() } else { String::new() } });
                continue;
            }
            _ => no("solo existe en su motor"),
        };
        skip("b", &f.kind, &f.schema, &f.title(), why);
    }

    // Vistas
    let mut held: Vec<&str> = vec![];
    for (side, m, own) in [("a", ma, &own.0), ("b", mb, &own.1)] {
        for v in m.views.iter().filter(|v| ours(own, v)) {
            skip(side, "view", &v.0, &v.1, EXT.into());
            if side == "a" {
                held.push(&v.1);
            }
        }
    }
    let mut taken: Vec<Name> = vec![]; // las de B que son pareja de una de A
    for (i, r) in done.views {
        let (schema, name, _) = &list[i];
        let mut fail = |m: &str| {
            skip("a", "view", schema, name, no(m));
            held.push(name);
        };
        let d = match r {
            Ok(d) => d,
            Err(m) => {
                fail(&m);
                continue;
            }
        };
        if taken.contains(&d.to) {
            fail(&format!("en el destino se llamaría igual que otra, «{}»", d.to.1));
            continue;
        }
        let o = mb.views.iter().find(|o| o.0 == d.to.0 && o.1 == d.to.1);
        if o.is_some_and(|o| o.2) {
            fail("en el destino es una vista materializada, que solo existe en PostgreSQL");
            continue;
        }
        taken.push(d.to.clone());
        if o.is_some_and(|o| x.same(&d.sql, &o.3)) {
            continue;
        }
        let stmts = view_change(e, mb, &sql_name(e, &d.to.0, &d.to.1), o, Some(&d.sql));
        out.push((Item { kind: "view", schema: schema.clone(), name: name.clone(), status: if o.is_some() { "change" } else { "add" }, diffs: text_diff("sql", "", Some(d.sql.clone()), o.map(|o| o.3.clone())), stmts, loses: false, note: show(&d.notes) }, d, None));
    }
    for o in mb.views.iter().filter(|v| !ours(&own.1, v) && !taken.contains(&(v.0.clone(), v.1.clone()))) {
        if held.iter().any(|n| eq(n, &o.1)) {
            skip("b", "view", &o.0, &o.1, HELD.into());
            continue;
        }
        let stmts = view_change(e, mb, &sql_name(e, &o.0, &o.1), Some(o), None);
        items.push(Item { kind: "view", schema: o.0.clone(), name: o.1.clone(), status: "drop", diffs: text_diff("sql", "", None, Some(o.3.clone())), stmts, loses: false, note: String::new() });
    }

    // Triggers
    let mut held: Vec<&schema::Trigger> = vec![];
    let mut keys: HashSet<String> = HashSet::new(); // los de B que son pareja de uno de A
    for (t, r) in triggers {
        let mut fail = |m: &str| {
            skip("a", "trigger", &t.schema, &t.name, no(m));
            held.push(t);
        };
        let d = match r {
            Ok(d) => d,
            Err(m) => {
                fail(&m);
                continue;
            }
        };
        let Some(on) = x.objs.iter().find(|o| o.from.0 == t.schema && o.from.1 == t.table).map(|o| o.to.clone()) else { continue };
        let olds: Vec<&schema::Trigger> = mb.triggers.iter().filter(|o| d.names.iter().any(|n| same_name(e, n, &o.name)) && (!pg || o.schema == on.0 && o.table == on.1)).collect();
        // La función de PostgreSQL necesita su nombre libre
        let funcs: Vec<&Routine> = rb.iter().filter(|r| pg && r.schema == "public" && r.args.is_empty() && d.names.iter().any(|n| r.name == format!("{n}_tg"))).collect();
        let other = |r: &&&Routine| !trigger_func(r) || mb.triggers.iter().any(|t| t.create[0] == r.create && !olds.iter().any(|o| std::ptr::eq(*o, t)));
        let equal = x.same_program(&d.stmts, &olds.iter().flat_map(|o| o.create.clone()).collect::<Vec<_>>());
        if let Some(f) = funcs.iter().find(other).filter(|_| !equal) {
            fail(&format!("en el destino ya hay otra función «{}»", f.name));
            continue;
        }
        let mine: Vec<String> = d.names.iter().map(|n| trigger_key(e, &on.0, &on.1, n)).collect();
        if mine.iter().any(|k| keys.contains(&if pg { k.clone() } else { k.to_lowercase() })) {
            fail("en el destino se llamaría igual que otro");
            continue;
        }
        keys.extend(mine.iter().map(|k| if pg { k.clone() } else { k.to_lowercase() }));
        if equal {
            continue;
        }
        let mut stmts: Vec<Stmt> = olds.iter().flat_map(|o| trigger_gone(e, mb, o)).collect();
        stmts.extend(funcs.iter().filter(|r| !olds.iter().any(|o| o.create[0] == r.create)).map(|r| st(0, r.drop_sql(e))));
        let undo: Vec<String> = olds.iter().flat_map(|o| o.create.clone()).collect();
        let last = d.stmts.len() - 1;
        stmts.extend(d.stmts.iter().enumerate().map(|(i, s)| Stmt { phase: 9, sql: s.clone(), key: if pg && i < last { String::new() } else { mine[if pg { 0 } else { i }].clone() }, needs: pg, before: d.before.clone(), undo: undo.clone(), ..Default::default() }));
        let mut note = show(&d.notes);
        let cascade = |m: &Model, n: &Name| m.tables.iter().filter(|x| x.schema == n.0 && x.name == n.1).flat_map(|x| &x.fks).any(|f| [&f.on_delete, &f.on_update].iter().any(|r| r.starts_with("CASCADE") || r.starts_with("SET ")));
        if (my || x.from == Engine::Mysql) && (cascade(ma, &(t.schema.clone(), t.table.clone())) || cascade(mb, &on)) {
            note = format!("{note} En MySQL, los cambios que llegan a la tabla por una relación en cascada no activan sus triggers; en los demás motores sí.").trim().into();
        }
        let b = (!olds.is_empty()).then(|| olds.iter().map(|o| o.create.join(";\n")).collect::<Vec<_>>().join(";\n"));
        out.push((Item { kind: "trigger", schema: t.schema.clone(), name: t.name.clone(), status: if olds.is_empty() { "add" } else { "change" }, diffs: text_diff("sql", &t.table, Some(d.sql.clone()), b), stmts, loses: false, note }, d, Some(on)));
    }
    for o in &mb.triggers {
        let key = trigger_key(e, &o.schema, &o.table, &o.name);
        if keys.contains(&if pg { key } else { key.to_lowercase() }) {
            continue;
        }
        let names = |t: &schema::Trigger| [t.name.clone(), format!("{}_{}", t.table, t.name)].into_iter().flat_map(|n| ["", "_insert", "_update", "_delete"].map(|s| format!("{n}{s}")));
        if held.iter().any(|t| names(t).any(|n| eq(&n, &o.name))) {
            skip("b", "trigger", &o.schema, &o.name, HELD.into());
            continue;
        }
        items.push(Item { kind: "trigger", schema: o.schema.clone(), name: o.name.clone(), status: "drop", diffs: text_diff("sql", &o.table, None, Some(o.create.join(";\n"))), stmts: trigger_gone(e, mb, o), loses: false, note: String::new() });
    }

    // Lo que necesita cada cosa y aún no está en B
    for (mut i, d, on) in out {
        let v = pieces(e, if d.stmts.is_empty() { std::slice::from_ref(&d.sql) } else { &d.stmts });
        let mut used = uses(e, &v, &x.objs, on.as_ref(), i.kind == "view");
        let mut needs = vec![];
        for u in &mut used {
            let Some(o) = x.objs.iter().find(|o| o.to.0 == u.0 && o.to.1 == u.1) else { continue };
            let there = mb.tables.iter().find(|t| t.schema == u.0 && t.name == u.1);
            let view = ma.views.iter().any(|v| v.0 == o.from.0 && v.1 == o.from.1);
            u.2.retain(|c| !view && !there.is_some_and(|t| t.cols.iter().any(|y| eq(&y.name, c))));
            let need = Need::new(if view { "view" } else { "table" }, &o.from.0, &o.from.1);
            if !x.there.iter().any(|t| t.0 == u.0 && t.1 == u.1) {
                needs.push(need);
            } else {
                needs.extend(u.2.iter().map(|c| Need { column: Some(o.cols.iter().find(|x| x.to == *c).map_or(c, |x| &x.name).clone()), ..need.clone() }));
            }
        }
        let asks: Vec<&(Name, Need, String)> = fresh.iter().filter(|f| d.uses.contains(&f.0) && (f.1.kind != i.kind || f.1.name != i.name || f.1.schema != i.schema)).collect();
        needs.extend(asks.iter().map(|f| f.1.clone()));
        if let Some(s) = i.stmts.iter_mut().rfind(|s| !s.weak && !s.sql.is_empty() && !s.key.is_empty()) {
            s.uses = used;
            s.asks = asks.iter().map(|f| f.2.clone()).collect();
        }
        let mut needs = needs.into_iter();
        i.diffs[0].needs = needs.next();
        i.diffs[0].also = needs.collect();
        items.push(i);
    }
    // Al quitar una vista se van sus triggers INSTEAD OF
    for i in items.iter_mut() {
        let l: Vec<Stmt> = mb.triggers.iter().filter(|t| i.stmts.iter().any(|s| !s.sql.is_empty() && s.key == format!("view {}", sql_name(e, &t.schema, &t.table)))).map(|t| Stmt { phase: 9, sql: t.create.last().unwrap().clone(), key: trigger_key(e, &t.schema, &t.table, &t.name), weak: true, needs: pg, ..Default::default() }).collect();
        i.stmts.extend(l);
    }
}

fn diff(kind: &str, name: &str, a: Option<String>, b: Option<String>) -> Diff {
    let loses = kind == "column" && a.is_none();
    Diff { kind: kind.into(), name: name.into(), a, b, loses, needs: None, also: vec![] }
}

/// Relación nueva, con la tabla que necesita si aún no está en B.
fn new_fk(name: &str, def: String, f: &ForeignKey, own: &Name, fresh: Fresh) -> Diff {
    Diff { needs: fresh.iter().find(|x| eq(&x.0, &f.ref_table) && x.1 != *own).map(|x| Need::new("table", &x.1 .0, &x.1 .1)), ..diff("fk", name, Some(def), None) }
}

fn list(e: Engine, l: &[String]) -> String {
    l.iter().map(|c| ident(e, c)).collect::<Vec<_>>().join(", ")
}

fn fk_def(e: Engine, t: &TableRef, f: &ForeignKey) -> String {
    let parent = if e == Engine::Postgres { qualified(e, &TableRef { db: String::new(), name: f.ref_table.clone(), schema: t.schema.clone() }) } else { ident(e, &f.ref_table) };
    let rule = |r: &str| if e == Engine::Mysql && r == "SET DEFAULT" || r.is_empty() { "NO ACTION".to_string() } else { r.to_string() };
    format!("FOREIGN KEY ({}) REFERENCES {parent} ({}) ON DELETE {} ON UPDATE {}", list(e, &f.columns), list(e, &f.ref_columns), rule(&f.on_delete), rule(&f.on_update))
}

fn index_def(e: Engine, t: &TableRef, i: &schema::Index) -> String {
    let (unique, name, cols) = (if i.unique { "UNIQUE " } else { "" }, ident(e, &i.name), list(e, &i.columns));
    match e {
        Engine::Mysql => format!("{unique}KEY {name} ({cols})"),
        _ => format!("CREATE {unique}INDEX {name} ON {} ({cols})", sql_name(e, &t.schema, &t.name)),
    }
}

/// Definición de una columna como la escribe el comparador del motor.
fn def(e: Engine, c: &Column) -> Res<String> {
    let d = definition(e, c, false)?;
    Ok(if e == Engine::Postgres && !c.comment.is_empty() { format!("{d} -- {}", c.comment) } else { d })
}

fn new_table(e: Engine, x: &Build, pick: Pick, fresh: Fresh) -> Res<Item> {
    let mut diffs = vec![];
    for (c, _) in &x.cols {
        diffs.push(diff("column", &c.name, Some(def(e, c)?), None));
    }
    if !x.pk.is_empty() {
        diffs.push(diff("primary", "", Some(format!("PRIMARY KEY ({})", list(e, &x.pk))), None));
    }
    diffs.extend(x.idx.iter().map(|i| diff("index", &i.name, Some(index_def(e, &x.dst, i)), None)));
    diffs.extend(x.fks.iter().map(|f| new_fk(&f.name, fk_def(e, &x.dst, f), f, &(x.src.schema.clone(), x.src.name.clone()), fresh)));
    let all = diffs.len();
    diffs.retain(|d| on(pick, &d.kind, &d.name));
    let (mut before, mut after) = (x.before.clone(), x.after.clone());
    if diffs.len() < all {
        let cols: Vec<_> = x.cols.iter().filter(|c| on(pick, "column", &c.0.name)).cloned().collect();
        if cols.is_empty() {
            return Err(format!("Marca al menos un campo de «{}»: una tabla no puede quedar sin campos.", x.src.name));
        }
        let pk = if on(pick, "primary", "") { &x.pk[..] } else { &[] };
        let idx: Vec<_> = x.idx.iter().filter(|i| on(pick, "index", &i.name)).cloned().collect();
        let fks: Vec<_> = x.fks.iter().filter(|f| on(pick, "fk", &f.name)).cloned().collect();
        (before, after) = statements(e, &x.dst, &cols, pk, &idx, &fks)?;
        uses_lost(&x.src.name, x.cols.iter().map(|c| &c.0.name).filter(|n| !cols.iter().any(|c| c.0.name == **n)), diffs.iter().filter(|d| ["index", "primary"].contains(&d.kind.as_str())).filter_map(|d| d.a.as_ref()), &fks)?;
    }
    let mut stmts: Vec<Stmt> = before.iter().map(|s| st(3, s.clone())).collect();
    stmts.extend(after.iter().map(|s| st(if s.starts_with("CREATE ") { 6 } else { 7 }, s.clone())));
    let fks: Vec<_> = x.fks.iter().filter(|f| on(pick, "fk", &f.name)).map(|f| ForeignKey { ref_schema: String::new(), ..f.clone() }).collect();
    stmts[0].after = Some(After::new(&x.dst.schema, &x.dst.name, x.cols.iter().map(|c| &c.0).filter(|c| on(pick, "column", &c.name)), &fks));
    Ok(Item { kind: "table", schema: x.src.schema.clone(), name: x.src.name.clone(), status: "add", diffs, stmts, loses: false, note: String::new() })
}

/// `INTEGER PRIMARY KEY` de SQLite se numera solo, lo pida la tabla o no.
fn rowid(e: Engine, t: &Tab, c: &Column) -> bool {
    e == Engine::Sqlite && c.pk && eq(&c.ty, "integer") && t.cols.iter().filter(|x| x.pk).count() == 1
}

fn auto(c: &Column) -> bool {
    c.auto || c.default.as_deref().is_some_and(|d| d.starts_with("nextval("))
}

/// Valor por defecto comparable. `None`: es una expresión propia del motor.
fn norm(e: Engine, k: &Kind, d: Option<&String>) -> Option<Option<String>> {
    let Some(d) = d else { return Some(None) };
    let v = translate::default(e, e, k, d)?;
    if v == "NULL" {
        return Some(None);
    }
    let v = v.strip_prefix('(').and_then(|x| x.strip_suffix(')')).unwrap_or(&v).to_string();
    let n = v.trim_matches('\'');
    // Cada motor escribe a su manera las horas, los números y el JSON
    let plain = numeric(k) && number(n).is_some() || v.len() > 1 && v.starts_with('\'');
    Some(Some(if plain { canon(k, k, Cell::Text(n.into())).text().unwrap_or(v) } else { v }))
}

/// Dice si `want`, el tipo traducido, es el de la columna `y`.
fn alike(want: &Kind, have: &Kind, y: &Column) -> bool {
    // MariaDB guarda JSON como longtext
    want == have || *want == Json && *have == Text && y.ty == "longtext" && y.collation == "utf8mb4_bin"
}

/// Dice si en `k` cabe todo lo que cabe en `want`. Solo cuenta cuando el tipo se eligió mirando los datos.
fn covers(k: &Kind, want: &Kind) -> bool {
    match (k, want) {
        (Text, Bytes) => false,
        (Text, _) => true,
        (Var(m), Var(n) | Char(n)) => m >= n,
        (Int(_), Bool) => true,
        (Int(m), Int(n)) => m >= n,
        (Dec(None), Dec(_) | Int(_) | BigUnsigned) => true,
        (Dec(Some((p, s))), Dec(Some((q, t)))) => s >= t && p - s >= q - t,
        (Dec(Some((p, s))), Int(8)) => p - s >= 19,
        (BigUnsigned, Int(8)) => true,
        (Double, Real | Int(_)) | (DateTime, Date) | (Interval, Time) => true,
        _ => k == want,
    }
}

/// Dice si un valor de tipo `was` puede quedar recortado, redondeado o sin sitio al pasar a `now`.
pub fn cuts(e: Engine, was: &str, now: &str, enums: &Enums) -> bool {
    if was == now {
        return false;
    }
    let (x, y) = (translate::parse(e, was, enums), translate::parse(e, now, enums));
    if e == Engine::Sqlite {
        // No impone longitudes ni decimales: solo un texto como «007» se guarda como número
        return numeric(&y) && !numeric(&x);
    }
    if let (Int(_) | BigUnsigned | Bool, Int(_) | BigUnsigned, Some(f), Some(r)) = (&x, &y, int_range(e, was), int_range(e, now)) {
        return f.0 < r.0 || f.1 > r.1;
    }
    // Caracteres que puede ocupar; `None`: sin límite
    let width = |k: &Kind| Some(match k {
        Char(n) | Var(n) => *n,
        Enum(v) => v.iter().map(|x| x.chars().count() as u32).max().unwrap_or(0),
        Bool => 5,
        Int(_) | BigUnsigned => 20,
        Dec(Some((p, _))) => p + 2,
        Real | Double => 24,
        Date => 10,
        Time => 17,
        DateTime | Zoned => 32,
        Uuid => 36,
        _ => return None,
    });
    let my = e == Engine::Mysql;
    // Bytes que caben en los tipos de MySQL sin longitud en caracteres
    let room = |t: &str| match t.split('(').next().unwrap_or("") {
        "tinytext" | "tinyblob" => 255,
        "text" | "blob" => 65_535,
        "mediumtext" | "mediumblob" => 16_777_215,
        "varbinary" | "binary" => size(t).unwrap_or(1),
        _ => u32::MAX,
    };
    let frac = |t: &str| size(t).unwrap_or(if my { 0 } else { 6 });
    match (&x, &y) {
        (_, Char(m) | Var(m)) => width(&x).map_or(true, |n| *m < n),
        (Text | Bytes, Text | Bytes) if my => room(now) < room(was),
        (_, Text) if my => room(now) < width(&x).map_or(u32::MAX, |n| n.saturating_mul(4)),
        (Enum(v), Enum(w)) => v.iter().any(|l| !w.contains(l)),
        (DateTime | Zoned, DateTime | Zoned) | (Time, Time) => frac(now) < frac(was),
        (Real | Double, Dec(None)) => false,
        (Dec(Some((p, _))), Double) => *p > 15,
        _ => !covers(&y, &x),
    }
}

/// Dice si dos campos con esos tipos pueden formar una relación. Ante la duda, sí: decide el servidor.
pub fn joins(e: Engine, x: &str, y: &str) -> bool {
    let kind = |t: &str| {
        let t = t.to_ascii_lowercase();
        let k = translate::parse(e, &t, &Enums::new());
        match k {
            Text | Var(_) | Char(_) | Enum(_) => "texto".into(),
            Other => String::new(),
            // PostgreSQL relaciona números de cualquier tamaño; MySQL exige el mismo tamaño y signo
            _ if e == Engine::Postgres && numeric(&k) && k != Bool => "número".into(),
            Date | DateTime | Zoned if e == Engine::Postgres => "fecha".into(),
            Dec(_) => t.replace(' ', ""),
            _ => format!("{}{}", t.split(['(', ' ']).next().unwrap_or(""), if t.contains("unsigned") { " unsigned" } else { "" }),
        }
    };
    let (x, y) = (kind(x), kind(y));
    e == Engine::Sqlite || x.is_empty() || y.is_empty() || x == y
}

/// Un lado de la comprobación de tipos: el tipo de partida, el elegido y cómo quedó escrito.
fn fits(e: Engine, first: &Kind, k: &Kind, c: &Column, have: &Kind, y: &Column) -> bool {
    let want = translate::parse(e, &c.ty, &Enums::new());
    let chosen = first != k || matches!(first, Dec(None) | BigUnsigned) || e == Engine::Mysql && matches!(k, Text | Bytes) && c.ty.starts_with("var");
    alike(&want, have, y) || chosen && covers(have, &want)
}

/// Números entre paréntesis de un tipo: varchar(20), datetime(3).
fn size(ty: &str) -> Option<u32> {
    ty.split_once('(')?.1.split([')', ',']).next()?.trim().parse().ok()
}

fn int_range(e: Engine, ty: &str) -> Option<(i128, i128)> {
    let t = ty.to_ascii_lowercase();
    let word = t.split(['(', ' ']).next().unwrap_or("");
    let bits = match (e, word) {
        (Engine::Sqlite, _) => 64,
        (_, "tinyint") => 8,
        (_, "smallint") => 16,
        (_, "mediumint") => 24,
        (_, "int" | "integer") => 32,
        (_, "bigint") => 64,
        _ => return None,
    };
    Some(if e == Engine::Mysql && t.contains("unsigned") { (0, (1 << bits) - 1) } else { (-(1 << (bits - 1)), (1 << (bits - 1)) - 1) })
}

/// Comprueba en los datos de A lo que el tipo por sí solo no garantiza que quepa en B.
async fn holds(a: &mut Side<'_>, t: &TableRef, x: &Column, first: &Kind, eb: Engine, y: &Column, ky: &Kind) -> Res<bool> {
    let e = a.c.engine();
    let c = ident(e, &x.name);
    let ty = y.ty.to_ascii_lowercase();
    let bad = match (first, ky) {
        (Int(_), Int(_) | BigUnsigned) => match (int_range(e, &x.ty), int_range(eb, &y.ty)) {
            (Some(f), Some(r)) if f.0 < r.0 || f.1 > r.1 => format!("{c} < {} OR {c} > {}", r.0.max(i64::MIN as i128), r.1.min(u64::MAX as i128)),
            _ => return Ok(true),
        },
        (DateTime | Zoned | Time, DateTime | Zoned | Time) if eb != Engine::Sqlite => {
            let n = size(&ty).unwrap_or(if eb == Engine::Mysql { 0 } else { 6 });
            if n >= 6 {
                return Ok(true);
            }
            match e {
                Engine::Mysql => format!("MICROSECOND({c}) % {} <> 0", 10u32.pow(6 - n)),
                Engine::Postgres => format!("extract(microseconds FROM {c})::bigint % {} <> 0", 10u32.pow(6 - n)),
                Engine::Sqlite => format!("instr({c}, '.') > 0 AND substr({c}, instr({c}, '.') + {}, {}) GLOB '*[1-9]*'", n + 1, 6 - n),
            }
        }
        (Text | Var(_) | Char(_) | Bytes | Json | Other, Text | Bytes) if eb == Engine::Mysql => {
            let bytes = match e { Engine::Mysql => format!("length({c})"), Engine::Postgres if *first == Bytes => format!("octet_length({c})"), Engine::Postgres => format!("octet_length({c}::text)"), Engine::Sqlite => format!("length(CAST({c} AS BLOB))") };
            match ty.split('(').next().unwrap_or("") {
                "tinytext" | "tinyblob" => format!("{bytes} > 255"),
                "text" | "blob" => format!("{bytes} > 65535"),
                "mediumtext" | "mediumblob" => format!("{bytes} > 16777215"),
                "varbinary" => format!("{bytes} > {}", size(&ty).unwrap_or(0)),
                // Rellena con ceros lo que no llega a su longitud
                "binary" => format!("{bytes} <> {}", size(&ty).unwrap_or(1)),
                _ => return Ok(true),
            }
        }
        (k, Enum(v)) if !matches!(k, Enum(_)) => format!("{c} NOT IN ({})", v.iter().map(|x| lit(e, x)).collect::<Vec<_>>().join(", ")),
        _ => return Ok(true),
    };
    Ok(a.c.texts(&format!("SELECT 1 FROM {} WHERE {bad} LIMIT 1", qualified(e, t))).await?.is_empty())
}

#[allow(clippy::too_many_arguments)]
async fn table(a: &mut Side<'_>, b: &mut Side<'_>, ma: &Model, mb: &Model, w: &Build, from: &Tab, o: &Tab, back: Option<&Build>, ena: &Enums, enb: &Enums, notes: &mut Vec<String>, pick: Pick<'_>, fresh: Fresh<'_>) -> Res<Option<Item>> {
    let (ea, eb) = (a.c.engine(), b.c.engine());
    let bare = TableRef { db: String::new(), schema: o.schema.clone(), name: o.name.clone() };
    let mut ds = Found::default();
    let mut cols = vec![];
    let mut changes = vec![]; // SQLite: cambios sobre su CREATE TABLE
    let mut types = vec![]; // valores nuevos de un enumerado propio de PostgreSQL
    let (mut off, mut add) = (vec![], vec![]);
    for (c, k) in &w.cols {
        let x = from.cols.iter().find(|x| x.name == c.name).ok_or("La tabla cambió mientras se comparaba.")?;
        let Some(y) = o.cols.iter().find(|y| y.name == c.name).or_else(|| o.cols.iter().find(|y| eq(&y.name, &c.name))) else {
            if take(pick, &mut ds, diff("column", &c.name, Some(def(eb, c)?), None)) {
                changes.push(Change::AddColumn { table: bare.clone(), column: c.clone() });
                cols.push(c.clone());
            }
            continue;
        };
        if y.generated {
            if !x.generated {
                notes.push(format!("«{}.{}» se calcula sola en el destino: no se cambia ni se copian sus valores.", o.name, y.name));
            }
            cols.push(y.clone());
            continue;
        }
        let r = back.and_then(|b| b.cols.iter().find(|r| r.0.name == y.name));
        let (first, ky) = (translate::parse(ea, &x.ty, ena), translate::parse(eb, &y.ty, enb));
        let own = enb.get(&y.ty);
        let same_ty = match (k, &ky) {
            (Enum(v), Enum(have)) if own.is_some() => {
                types.extend(v.iter().filter(|l| !have.contains(l)).map(|l| (y, l.clone())));
                true
            }
            (Enum(v), Enum(have)) => v == have,
            _ => {
                let straight = fits(eb, &first, k, c, &ky, y);
                // Si los datos de A obligaron a cambiar de tipo, no vale lo que diría la copia inversa
                // Un texto que se acorta para poder indexarlo en MySQL no cuenta como cambio
                let kept = first == *k || eb == Engine::Mysql && *k == Text && matches!(first, Interval | Other | Var(_) | Char(_));
                let reverse = || kept && r.is_some_and(|(c, k)| fits(ea, &ky, k, c, &first, x));
                (straight || reverse()) && holds(a, &w.src, x, &first, eb, y, &ky).await?
            }
        };
        // Los valores que admite un enumerado traducido están en una restricción aparte
        if let (Enum(v), None) = (k, own) {
            let mine = |p: &&Part| p.kind == "check" && {
                let i = ident(eb, &y.name);
                match eb {
                    Engine::Postgres => [&y.name, &i].iter().any(|n| p.def.contains(&format!("({n}::text = ANY (")) || p.def.contains(&format!("({n} = ANY ("))),
                    _ => p.def.starts_with(&format!("CHECK ({i} IN (")),
                }
            };
            if let Some(p) = o.parts.iter().find(mine) {
                let have: HashSet<String> = labels(&p.def).into_iter().collect();
                if have != v.iter().cloned().collect() {
                    let new = format!("CHECK ({} IN ({}))", ident(eb, &y.name), v.iter().map(|x| lit(eb, x)).collect::<Vec<_>>().join(", "));
                    if take(pick, &mut ds, diff("check", &p.name, Some(new.clone()), Some(p.def.clone()))) {
                        off.push(p.def.clone());
                        add.push(new);
                    }
                }
            }
        }
        let loose = rowid(ea, from, x) || rowid(eb, o, y);
        let same_auto = loose || c.auto == auto(y) || r.is_some_and(|r| r.0.auto == auto(x));
        let same_null = c.nullable == (y.nullable && !y.pk);
        let known = |d: &Option<Option<String>>| d.is_some();
        let same_def = c.auto || auto(y) || auto(x) || x.generated || {
            // Sin traducción no hay con qué comparar
            let lost = x.default.is_some() && c.default.is_none() && norm(ea, &first, x.default.as_ref()) != Some(None);
            let (p, q) = (norm(eb, &ky, c.default.as_ref()), norm(eb, &ky, y.default.as_ref()));
            lost || !known(&p) || !known(&q) || p == q || r.is_some_and(|r| { let (p, q) = (norm(ea, &first, r.0.default.as_ref()), norm(ea, &first, x.default.as_ref())); known(&p) && p == q && r.0.default.is_some() })
        };
        let same_note = ea == Engine::Sqlite || eb == Engine::Sqlite || c.comment == y.comment;
        if same_ty && same_auto && same_null && same_def && same_note {
            cols.push(y.clone());
            continue;
        }
        let mut n = y.clone();
        if !same_ty {
            n.ty = c.ty.clone();
            n.base_ty = c.ty.split('(').next().unwrap_or("").into();
            if !c.collation.is_empty() {
                n.collation = c.collation.clone();
            }
        }
        if !same_ty || !same_def {
            let lost = x.default.is_some() && c.default.is_none();
            if !lost && !auto(y) {
                n.default = c.default.clone();
            }
        }
        if !same_auto {
            n.auto = c.auto;
            if c.auto && eb == Engine::Sqlite {
                n.ty = "INTEGER".into(); // con INT, SQLite no numera las filas
            }
            n.default = if c.auto { None } else { c.default.clone() };
        }
        if !same_null {
            n.nullable = c.nullable;
        }
        if !same_note {
            n.comment = c.comment.clone();
        }
        let was = o.parts.iter().find(|p| p.kind == "column" && p.name == y.name).map(|p| p.def.clone());
        let loses = cuts(eb, &y.ty, &n.ty, enb);
        if take(pick, &mut ds, Diff { loses, ..diff("column", &y.name, Some(def(eb, &n)?), was) }) {
            changes.push(Change::ChangeColumn { table: bare.clone(), old: y.clone(), new: n.clone() });
            cols.push(n);
        } else {
            cols.push(y.clone());
        }
    }
    let extra: Vec<&Column> = o.cols.iter().filter(|y| !cols.iter().any(|c| c.name == y.name)).collect();
    for y in extra {
        let gone = take(pick, &mut ds, Diff { loses: !y.generated, ..diff("column", &y.name, None, o.parts.iter().find(|p| p.kind == "column" && p.name == y.name).map(|p| p.def.clone())) });
        if gone {
            changes.push(Change::DropColumn { table: bare.clone(), name: y.name.clone() });
        } else {
            cols.push(y.clone());
        }
    }

    // Clave primaria
    let (ia, ib) = (schema::indexes(a.c, &w.src).await?, schema::indexes(b.c, &w.dst).await?);
    let pk: Vec<String> = ib.iter().find(|i| i.primary).map(|i| i.columns.clone()).unwrap_or_else(|| o.cols.iter().filter(|c| c.pk).map(|c| c.name.clone()).collect());
    if !same_list(&pk, &w.pk) {
        let name = o.parts.iter().find(|p| p.kind == "primary").map(|p| p.name.clone()).filter(|_| eb == Engine::Postgres);
        let show = |l: &[String]| (!l.is_empty()).then(|| format!("PRIMARY KEY ({})", list(eb, l)));
        if take(pick, &mut ds, diff("primary", &name.unwrap_or_else(|| if eb == Engine::Postgres { format!("{}_pkey", o.name) } else { String::new() }), show(&w.pk), show(&pk))) {
            changes.push(Change::SetPk { table: bare.clone(), columns: w.pk.clone(), old: None });
        }
    }

    // Índices, por sus columnas: el nombre puede haber cambiado al copiarlos
    let has = |l: &[schema::Index], i: &schema::Index| l.iter().any(|x| x.unique == i.unique && same_list(&x.columns, &i.columns));
    // MySQL crea un índice por cada clave foránea, que en otro motor no existe
    let implied = |i: &schema::Index, fks: &[ForeignKey]| !i.unique && (ea == Engine::Mysql || eb == Engine::Mysql) && fks.iter().any(|f| same_list(&f.columns, &i.columns));
    let index_sql = |i: &schema::Index| index_def(eb, &w.dst, i);
    let mut indexes: Vec<String> = o.create.iter().skip(1).cloned().collect(); // SQLite: los que se conservan
    let mut uniques = vec![];
    let (mut made, mut quit) = (vec![], vec![]); // todos los que faltan y los que sobran, se elijan o no
    for i in w.idx.iter().filter(|i| !has(&ib, i) && !implied(i, &w.fks)) {
        let mut i = i.clone();
        let base = i.name.clone();
        for n in 2.. {
            if !ib.iter().any(|x| eq(&x.name, &i.name)) {
                break;
            }
            i.name = format!("{}_{n}", crate::output::clip(&base, 58));
        }
        if take(pick, &mut ds, diff("index", &i.name, Some(index_sql(&i)), None)) {
            indexes.push(index_sql(&i));
        }
        made.push(i);
    }
    for i in back.map(|b| &b.idx[..]).unwrap_or_default() {
        // Se busca el original de B, que puede llamarse de otra forma en la traducción
        let Some(real) = ib.iter().find(|x| !x.primary && x.unique == i.unique && same_list(&x.columns, &i.columns)) else { continue };
        if has(&ia, i) || implied(i, &o.fks) || i.unique && same_list(&i.columns, &w.pk) {
            continue;
        }
        let part = o.parts.iter().find(|p| p.name == real.name && ["index", "check"].contains(&p.kind.as_str()));
        let text = part.map_or_else(|| format!("UNIQUE ({})", list(eb, &real.columns)), |p| p.def.clone());
        let kind = if eb == Engine::Postgres && real.constraint || part.is_none() { "check" } else { "index" };
        if kind == "index" {
            quit.push(real.name.clone());
        }
        if !take(pick, &mut ds, diff(kind, &real.name, None, Some(text.clone()))) {
            continue;
        }
        if eb == Engine::Sqlite && part.is_none() {
            uniques.push(real.columns.clone());
        } else {
            indexes.retain(|s| *s != text);
        }
    }

    if eb == Engine::Mysql {
        // MySQL no deja quitar el índice en el que se apoya una relación: se le da otro en el mismo cambio
        let starts = |l: &[String], f: &ForeignKey| l.len() >= f.columns.len() && same_list(&l[..f.columns.len()], &f.columns);
        let bare = |pick: Pick| -> Vec<Diff> {
            let gone = |n: &str| quit.iter().any(|q| q == n) && on(pick, "index", n);
            let comes = |i: &schema::Index| !has(&ib, i) && made.iter().find(|m| m.unique == i.unique && m.columns == i.columns).map_or(true, |m| on(pick, "index", &m.name));
            let alone = w.fks.iter().filter(|f| ib.iter().any(|i| gone(&i.name) && starts(&i.columns, f)) && !ib.iter().any(|i| !gone(&i.name) && starts(&i.columns, f)) && !w.idx.iter().any(|i| comes(i) && starts(&i.columns, f)));
            alone.map(|f| schema::Index { name: format!("{}_idx", crate::output::clip(&f.name, 58)), columns: f.columns.clone(), ..Default::default() }).map(|i| diff("index", &i.name, Some(index_sql(&i)), None)).collect()
        };
        // El que hace falta con lo elegido y el que se eligió de la lista completa
        for d in bare(pick).into_iter().chain(bare(None).into_iter().filter(|d| on(pick, "index", &d.name))) {
            if !ds.on.iter().any(|x| x.kind == "index" && x.name == d.name) {
                ds.on.push(d);
            }
        }
    }

    // Relaciones
    let rule = |r: &str| if ["", "RESTRICT"].contains(&r) || r == "SET DEFAULT" && (ea == Engine::Mysql || eb == Engine::Mysql) { "NO ACTION".to_string() } else { r.to_string() };
    let same_fk = |x: &ForeignKey, y: &ForeignKey| same_list(&x.columns, &y.columns) && eq(&x.ref_table, &y.ref_table) && (same_list(&x.ref_columns, &y.ref_columns) || y.ref_columns.iter().any(String::is_empty)) && rule(&x.on_delete) == rule(&y.on_delete) && rule(&x.on_update) == rule(&y.on_update);
    let show_fk = |f: &ForeignKey| o.parts.iter().find(|p| p.kind == "fk" && p.name == f.name).map_or_else(|| fk_def(eb, &bare, f), |p| p.def.clone());
    let mut fks = o.fks.clone(); // las que habrá al terminar
    for f in o.fks.iter().filter(|f| !w.fks.iter().any(|x| same_fk(x, f))) {
        // Una relación con otra base no existe en A porque no se puede traducir
        if !f.ref_schema.is_empty() && eb == Engine::Mysql {
            continue;
        }
        // Las de SQLite no tienen nombre: se llaman como al copiarlas a otro motor
        let alone = o.fks.iter().filter(|x| same_list(&x.columns, &f.columns)).count() == 1;
        let name = if eb == Engine::Sqlite && alone { format!("{}_{}_fkey", o.name, f.columns.join("_")) } else { f.name.clone() };
        if take(pick, &mut ds, diff("fk", &name, None, Some(show_fk(f)))) {
            changes.push(Change::DropFk { table: bare.clone(), name: f.name.clone(), columns: f.columns.clone() });
            fks.retain(|x| x.name != f.name);
        }
    }
    for f in w.fks.iter().filter(|f| !o.fks.iter().any(|y| same_fk(f, y))) {
        let mut name = f.name.clone();
        for n in 2.. {
            if !o.parts.iter().any(|p| eq(&p.name, &name)) {
                break;
            }
            name = format!("{}_{n}", crate::output::clip(&f.name, 58));
        }
        let d = fk_def(eb, &bare, f);
        let full = format!("CONSTRAINT {} {d}", ident(eb, &name));
        if take(pick, &mut ds, new_fk(&name, if eb == Engine::Postgres { d } else { full.clone() }, f, &(from.schema.clone(), from.name.clone()), fresh)) {
            add.push(full);
            fks.push(ForeignKey { name, ref_schema: String::new(), ..f.clone() });
        }
    }
    types.retain(|(y, _): &(&Column, String)| on(pick, "values", &y.name));
    let Found { on: mut ds, off: rest } = ds;
    if ds.is_empty() && types.is_empty() {
        return Ok(None);
    }
    let lost: Vec<&String> = w.cols.iter().map(|c| &c.0.name).chain(o.cols.iter().map(|c| &c.name)).filter(|n| pick.is_some() && !cols.iter().any(|c| eq(&c.name, n))).collect();
    // Lo que se podía marcar y sigue en B, y lo que se añade. Lo que no tiene traducción no se puede marcar
    let used = |d: &&Diff| ["index", "check", "primary"].contains(&d.kind.as_str());
    uses_lost(&from.name, lost.iter().copied(), rest.iter().filter(used).filter_map(|d| d.b.as_ref()).chain(ds.iter().filter(used).filter_map(|d| d.a.as_ref())), &fks)?;

    let mut want = Tab { schema: o.schema.clone(), name: o.name.clone(), parts: ds.iter().filter_map(|d| Some(Part::new(&d.kind, &d.name, d.a.clone()?))).collect(), cols, fks, create: vec![], owned: vec![] };
    if eb == Engine::Sqlite {
        // Un borrado de columna va al final: antes hay que quitar las claves que la usan
        changes.sort_by_key(|c| matches!(c, Change::DropColumn { .. }));
        want.create = vec![sqlite::amend(&o.create[0], &changes, &uniques, &off, &add)?];
        uses_lost(&from.name, lost.into_iter(), indexes.iter(), &[])?;
        want.create.extend(indexes);
    }
    let (mut stmts, note) = if ds.is_empty() { (vec![], String::new()) } else { alter(eb, &want, o, &ds, mb) };
    if eb == Engine::Postgres {
        for y in &o.cols {
            let Some(n) = want.cols.iter().find(|n| n.name == y.name && n.ty != y.ty) else { continue };
            let (c, to) = (ident(eb, &y.name), translate::parse(eb, &n.ty, enb));
            let using = format!(" USING {c}::");
            let new = match (translate::parse(eb, &y.ty, enb), to) {
                (Bool, k) if numeric(&k) => format!(" USING {c}::int::"),
                (k, Bool) if numeric(&k) => format!(" USING ({c} <> 0)::"),
                _ => format!(" USING {c}::text::"),
            };
            stmts.iter_mut().filter(|s| s.sql.contains(&format!("ALTER COLUMN {c} TYPE "))).for_each(|s| if !s.sql.contains(" USING (") && !s.sql.contains("::text::") { s.sql = s.sql.replace(&using, &new) });
        }
        for (y, l) in types {
            stmts.push(st(1, format!("ALTER TYPE {} ADD VALUE IF NOT EXISTS {}", y.ty, lit(eb, &l))));
            ds.push(diff("values", &y.name, Some(l), Some(enb[&y.ty].join(", "))));
        }
    }
    let _ = ma;
    ds.retain(|d| on(pick, &d.kind, &d.name)); // sin el índice de apoyo que se añadió por necesidad
    let loses = ds.iter().any(|d| d.loses);
    Ok(Some(Item { kind: "table", schema: from.schema.clone(), name: from.name.clone(), status: "change", diffs: ds, stmts, loses, note }))
}

// ---------------------------------------------------------------- valores

fn numeric(k: &Kind) -> bool {
    matches!(k, Bool | Int(_) | BigUnsigned | Dec(_) | Real | Double)
}

/// Número sin ceros ni signos de más, con todas sus cifras.
fn number(s: &str) -> Option<String> {
    let f: f64 = s.parse().ok()?;
    if !f.is_finite() {
        return Some(if f.is_nan() { "NaN" } else if f > 0.0 { "Infinity" } else { "-Infinity" }.into());
    }
    let s = if s.contains(['e', 'E']) { f.to_string() } else { s.to_string() };
    let (neg, s) = s.strip_prefix('-').map_or((false, s.trim_start_matches('+')), |x| (true, x));
    let (i, d) = s.split_once('.').unwrap_or((s, ""));
    let (i, d) = (i.trim_start_matches('0'), d.trim_end_matches('0'));
    let v = format!("{}{}{d}", if i.is_empty() { "0" } else { i }, if d.is_empty() { "" } else { "." });
    Some(if neg && v != "0" { format!("-{v}") } else { v })
}

/// Redondeo decimal exacto, alejándose de cero en el punto medio como MySQL y PostgreSQL.
fn round(v: String, scale: usize) -> String {
    let Some((i, d)) = v.split_once('.') else { return v };
    if d.len() <= scale {
        return v;
    }
    let up = d.as_bytes()[scale] >= b'5';
    let mut n: Vec<u8> = format!("{}{}", i.trim_start_matches('-'), &d[..scale]).into_bytes();
    if up {
        let mut p = n.len();
        loop {
            if p == 0 {
                n.insert(0, b'1');
                break;
            }
            p -= 1;
            if n[p] == b'9' { n[p] = b'0' } else { n[p] += 1; break }
        }
    }
    let n = String::from_utf8(n).unwrap();
    let (i2, d2) = n.split_at(n.len() - scale);
    number(&format!("{}{i2}.{d2}", if v.starts_with('-') { "-" } else { "" })).unwrap_or(v)
}

/// Fecha y hora en UTC, sin ceros finales. `None` si no tiene esa forma.
pub fn moment(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let n = |a: usize, z: usize| s.get(a..z).filter(|x| x.bytes().all(|c| c.is_ascii_digit()))?.parse::<i64>().ok();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    if b.len() == 10 {
        return Some(format!("{s} 00:00:00"));
    }
    if !matches!(b[10], b' ' | b'T') || b.get(13) != Some(&b':') {
        return None;
    }
    let (h, mi) = (n(11, 13)?, n(14, 16)?);
    let mut p = 16;
    let mut sec = 0;
    if b.get(16) == Some(&b':') {
        sec = n(17, 19)?;
        p = 19;
    }
    let (mut frac, mut carry) = (String::new(), 0);
    if b.get(p) == Some(&b'.') {
        let z = s[p + 1..].bytes().take_while(u8::is_ascii_digit).count();
        frac = s[p + 1..p + 1 + z.min(6)].into();
        // Los servidores guardan seis cifras y redondean la séptima
        if b.get(p + 7).is_some_and(|c| z > 6 && *c >= b'5') {
            let n = frac.parse::<u32>().ok()? + 1;
            (frac, carry) = (format!("{:06}", n % 1_000_000), i64::from(n / 1_000_000));
        }
        p += 1 + z;
    }
    let zone = s[p..].trim();
    let mut off = 0;
    if !zone.is_empty() && zone != "Z" {
        let sign = match zone.as_bytes()[0] { b'+' => 1, b'-' => -1, _ => return None };
        let z: String = zone[1..].chars().filter(|c| *c != ':').collect();
        if !(z.len() == 2 || z.len() == 4) || !z.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        off = sign * (z[..2].parse::<i64>().ok()? * 60 + z.get(2..4).map_or(Some(0), |x| x.parse().ok())?);
    }
    let frac = frac.trim_end_matches('0');
    let tail = if frac.is_empty() { String::new() } else { format!(".{frac}") };
    if off == 0 && carry == 0 {
        return Some(format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{sec:02}{tail}"));
    }
    // Días desde 1970 y vuelta, sin dependencias (algoritmo de Hinnant)
    let (yy, mm) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = yy.div_euclid(400);
    let (yoe, doy) = (yy - era * 400, (153 * mm + 2) / 5 + d - 1);
    let mut t = (era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy) * 86400 + (h * 60 + mi - off) * 60 + sec + carry;
    let day = t.div_euclid(86400);
    t = t.rem_euclid(86400);
    let era = day.div_euclid(146097);
    let doe = day - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    Some(format!("{:04}-{m:02}-{:02} {:02}:{:02}:{:02}{tail}", yoe + era * 400 + i64::from(m <= 2), doy - (153 * mp + 2) / 5 + 1, t / 3600, t / 60 % 60, t % 60))
}

fn json(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value::*;
    match v {
        Array(l) => Array(l.into_iter().map(json).collect()),
        Object(m) => {
            // Cada motor ordena las claves a su manera
            let mut l: Vec<_> = m.into_iter().collect();
            l.sort_by(|a, b| a.0.cmp(&b.0));
            Object(l.into_iter().map(|(k, v)| (k, json(v))).collect())
        }
        Number(n) => match n.as_f64() {
            Some(f) if !n.is_i64() && !n.is_u64() && f.fract() == 0.0 && f.abs() < 9e15 => Number((f as i64).into()),
            _ => Number(n),
        },
        v => v,
    }
}

/// Valor en la forma común a los dos tipos: dos celdas que guardan lo mismo quedan idénticas. `to` es el tipo en B.
pub fn canon(from: &Kind, to: &Kind, v: Cell) -> Cell {
    let any = |k: Kind| *from == k || *to == k;
    let s = match v {
        Cell::Null => return Cell::Null,
        Cell::Blob { b, len } if any(Bytes) => return Cell::Blob { b, len },
        Cell::Blob { b, len } => match unhex(&b).ok().and_then(|x| String::from_utf8(x).ok()) {
            Some(s) => s,
            None => return Cell::Blob { b, len },
        },
        Cell::Text(s) | Cell::Num { n: s } => s,
    };
    if any(Bytes) {
        return Cell::Blob { b: hex(s.as_bytes()), len: s.len() };
    }
    let time = |k: &Kind| matches!(k, Date | DateTime | Zoned);
    if numeric(from) || numeric(to) {
        let word = match s.to_ascii_lowercase().as_str() { "true" | "t" if any(Bool) => "1".to_string(), "false" | "f" if any(Bool) => "0".to_string(), _ => s.clone() };
        let Some(mut n) = number(&word) else { return Cell::Text(s) };
        if any(Real) || any(Double) {
            let f: f64 = n.parse().unwrap_or(0.0);
            if f.is_finite() {
                n = if any(Real) { (f as f32).to_string() } else { f.to_string() };
                n = number(&n).unwrap_or(n);
            }
        }
        match to {
            Bool if n != "0" => n = "1".into(),
            Dec(Some((_, d))) => n = round(n, *d as usize),
            _ => {}
        }
        return Cell::Num { n };
    }
    if time(from) || time(to) {
        if s.starts_with("0000-00-00") {
            return Cell::Null; // MySQL las admite; al copiarlas quedan vacías
        }
        return Cell::Text(match moment(&s) {
            Some(m) if any(Date) && m.ends_with(" 00:00:00") => m[..10].into(),
            Some(m) => m,
            None => s,
        });
    }
    if any(Time) || any(Interval) {
        let s = if any(Time) && s.len() == 5 && s.as_bytes()[2] == b':' { s + ":00" } else { s };
        return Cell::Text(if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').into() } else { s });
    }
    if any(Json) {
        return Cell::Text(serde_json::from_str(&s).map(|v| json(v).to_string()).unwrap_or(s));
    }
    if any(Uuid) {
        return Cell::Text(s.to_ascii_lowercase());
    }
    if matches!(from, Char(_)) || matches!(to, Char(_)) {
        return Cell::Text(s.trim_end_matches(' ').into());
    }
    Cell::Text(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values() {
        let t = |s: &str| Cell::Text(s.into());
        let c = |a: Kind, b: Kind, s: &str| match canon(&a, &b, t(s)) { Cell::Num { n } | Cell::Text(n) => n, x => format!("{x:?}") };
        let d = || Dec(Some((10, 2)));
        for (got, want) in [
            (c(d(), d(), "0012.50"), "12.5"), (c(Double, d(), "0.30000000000000004"), "0.3"), (c(Dec(None), d(), "-9.995"), "-10"), (c(Dec(None), d(), "-0.001"), "0"),
            (c(Bool, Bool, "true"), "1"), (c(Bool, Int(2), "f"), "0"), (c(Real, Double, "3.140000104904175"), "3.14"), (c(Double, Double, "1e20"), "100000000000000000000"),
            (c(Double, Double, "-inf"), "-Infinity"), (c(Dec(None), Text, "123456789012345678901234567890.10"), "123456789012345678901234567890.1"),
            (c(Zoned, Zoned, "2024-03-01T00:30:00.1200000+02:00"), "2024-02-29 22:30:00.12"), (c(DateTime, Zoned, "2024-12-31 23:00:00-01:30"), "2025-01-01 00:30:00"),
            (c(DateTime, DateTime, "2024-12-31T23:59:59.9999999"), "2025-01-01 00:00:00"), (c(DateTime, DateTime, "2024-05-06 10:11:12.1234567"), "2024-05-06 10:11:12.123457"),
            (c(Date, DateTime, "2024-05-06"), "2024-05-06"), (c(Zoned, Text, "2024-05-06 10:00:00+00"), "2024-05-06 10:00:00"), (c(DateTime, DateTime, "ayer"), "ayer"),
            (c(Time, Time, "10:00:00.500000"), "10:00:00.5"), (c(Json, Json, r#"{"b":1.0, "a":[1e2]}"#), r#"{"a":[100],"b":1}"#), (c(Char(5), Char(5), "ab   "), "ab"), (c(Uuid, Char(36), "AB"), "ab"),
        ] {
            assert_eq!(got, want);
        }
        assert_eq!(canon(&DateTime, &DateTime, t("0000-00-00 00:00:00")), Cell::Null);
        assert_eq!(canon(&Text, &Bytes, t("a")), Cell::Blob { b: "61".into(), len: 1 });
    }

    use crate::{
        compare::{self, rows, sync},
        tests::{choose, one_by_one, row_picks, whole},
        db::{Config, Ssl},
        transfer,
    };

    const PAIRS: [&str; 4] = ["my", "ma", "pg", "li"];

    fn port(k: &str) -> Option<u16> {
        std::env::var(k).ok().map(|p| p.parse().unwrap())
    }
    async fn open(e: Engine, port: u16, db: &str) -> Conn {
        let user = if e == Engine::Mysql { "root" } else { "postgres" };
        let cfg = Config { id: String::new(), name: "t".into(), engine: e, host: "127.0.0.1".into(), port, user: user.into(), database: db.into(), ssl: Ssl::Prefer, save_password: false, ..serde_json::from_str("{\"name\":\"\",\"engine\":\"mysql\"}").unwrap() };
        Conn::open(&cfg, "", "").await.unwrap()
    }
    async fn all(c: &mut Conn, l: &[&str]) {
        for s in l {
            c.exec(s).await.unwrap_or_else(|m| panic!("{s}: {m}"));
        }
    }
    /// Base vacía y su nombre; `None` si ese motor no está disponible.
    async fn fresh(k: &str, name: &str) -> Option<(Conn, String)> {
        let db = format!("x_{name}");
        Some(match k {
            "li" => {
                let f = std::env::temp_dir().join(format!("castorsin-{}.db", uuid::Uuid::new_v4()));
                std::fs::File::create(&f).unwrap();
                (open(Engine::Sqlite, 0, &f.to_string_lossy()).await, "main".into())
            }
            "pg" => {
                let p = port("CASTORSIN_TEST_PG")?;
                let mut c = open(Engine::Postgres, p, "postgres").await;
                all(&mut c, &[&format!("drop database if exists {db} with (force)"), &format!("create database {db}")]).await;
                (open(Engine::Postgres, p, &db).await, db)
            }
            _ => {
                let p = port(if k == "my" { "CASTORSIN_TEST_MYSQL" } else { "CASTORSIN_TEST_MARIA" })?;
                let mut c = open(Engine::Mysql, p, "").await;
                all(&mut c, &[&format!("drop database if exists {db}"), &format!("create database {db}")]).await;
                (open(Engine::Mysql, p, &db).await, db)
            }
        })
    }
    async fn clean(k: &str, name: &str) {
        let q = format!("drop database if exists x_{name}{}", if k == "pg" { " with (force)" } else { "" });
        match k {
            "pg" => open(Engine::Postgres, port("CASTORSIN_TEST_PG").unwrap(), "postgres").await.exec(&q).await.unwrap(),
            "my" | "ma" => open(Engine::Mysql, port(if k == "my" { "CASTORSIN_TEST_MYSQL" } else { "CASTORSIN_TEST_MARIA" }).unwrap(), "").await.exec(&q).await.unwrap(),
            _ => {}
        }
    }

    /// Una base propia de cada motor, con lo que más se confunde al traducir.
    fn seed(k: &str) -> Vec<&'static str> {
        match k {
            "my" | "ma" => vec![
                "create table padre (id int unsigned auto_increment primary key, nombre varchar(40) not null, estado enum('alta','baja','it''s') not null default 'alta', unique key u_nombre (nombre))",
                "create table hija (id bigint unsigned auto_increment primary key, padre_id int unsigned, activo tinyint(1) not null default 1, precio decimal(12,3) not null default 0.000, r float, d double, corto smallint unsigned default 7, y year, creado datetime not null default current_timestamp, visto timestamp(3) null, dia date default '2024-01-02', hora time, notas text, j json, b varbinary(8), c char(5), calc int generated always as (corto * 2) stored, key k_padre (padre_id, activo), constraint fk_p foreign key (padre_id) references padre (id) on delete cascade)",
                "create table suelta (a int, t varchar(20))",
                "create table `Rara Ñ` (`clave uno` varchar(10) collate utf8mb4_bin, dos date, valor decimal(30,10), primary key (`clave uno`, dos))",
                "insert into padre (nombre, estado) values ('Ñandú', 'it''s'), ('b', 'baja')",
                "insert into hija (padre_id, activo, precio, r, d, corto, y, visto, hora, notas, j, b, c) values (1, 1, 12.5, 3.14, 1e20, 60000, 2024, '2024-05-06 10:11:12.120', '10:00:01', 'a\\\\b''c', '{\"b\": 1.5, \"a\": [1, null]}', 0x00ff, 'ab'), (null, 0, -0.001, null, -0.1, null, null, null, '30:00:00', null, null, null, null)",
                "insert into suelta values (1, 'x'), (1, 'x'), (null, null)",
                "insert into `Rara Ñ` values ('A', '2024-01-01', 12345678901234567890.0123456789), ('a', '2024-01-01', 0)",
                "create view v as select id from padre", "create trigger tg before insert on suelta for each row set new.a = new.a",
            ],
            "pg" => vec![
                "create type animo as enum ('bien','mal')", "create schema otro",
                "create table padre (id int generated by default as identity primary key, nombre varchar(40) not null unique, animo animo default 'bien', ip inet)",
                "create table hija (id bigserial primary key, padre_id int references padre (id) on delete set null, activo boolean not null default true, precio numeric(12,3) default 0, libre numeric, r real, d double precision default 1.5, creado timestamp not null default now(), visto timestamptz, dia date default current_date, hora time, notas text default 'hola', j jsonb default '{}', b bytea, u uuid, c char(5), l int[], i interval)",
                "create index k_padre on hija (padre_id, activo)", "create index parcial on hija (dia) where activo",
                "create table otro.suelta (a int, t text)", "create table larga (codigo text primary key, x smallint check (x > 0))",
                "insert into padre (nombre, animo, ip) values ('Ñandú', 'mal', '10.0.0.1'), ('b', null, null)",
                "insert into hija (padre_id, activo, precio, libre, r, d, creado, visto, hora, j, b, u, c, l, i) values (1, true, 12.5, 123456789.123456, 3.14, 1e20, '2024-05-06 10:11:12.123456', '2024-05-06 10:11:12.5+02', '10:00:01.25', '{\"b\": 1.0, \"a\": [1, null]}', '\\x00ff', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'ab', '{1,2}', '1 day 02:00:00'), (null, false, -0.001, null, null, -0.1, '1999-12-31', '1850-01-01', null, null, null, null, null, null, null)",
                "insert into otro.suelta values (1, 'x'), (1, 'x'), (null, null)", "insert into larga values ('A', 1), ('a', 2)",
                "create view v as select id from padre", "create function f() returns int language sql as 'select 1'",
            ],
            _ => vec![
                "create table padre (id integer primary key autoincrement, nombre varchar(40) not null unique, estado text default 'x')",
                "create table hija (id int primary key, padre_id int references padre (id) on delete cascade, activo boolean not null default 1, precio decimal(12,3) default 0, ruido decimal(8,2), d real, creado datetime default current_timestamp, visto timestamptz, dia date, hora time, notas text, j json, b blob, u uuid, corto varchar(3), libre)",
                "create index k_padre on hija (padre_id, activo)", "create table suelta (a int, t text)", "create table doble (a int, b varchar(9), n int, primary key (a, b)) without rowid",
                "insert into padre (nombre) values ('Ñandú'), ('b')",
                "insert into hija values (1, 1, 1, 12.5, 0.1 + 0.2, 1e20, '2024-05-06T10:11:12.1234567', '2024-05-06 10:11:12+02:00', '2024-05-06', '10:00:01', 'a\\b''c', '{\"b\": 1.0, \"a\": [1, null]}', x'00ff', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'largo', 5), (3000000000, null, 0, -0.001, 1.239, -0.1, '1999-12-31 00:00:00', null, null, null, null, null, null, null, null, 'x')",
                "insert into suelta values (1, 'x'), (1, 'x'), (null, null)", "insert into doble values (1, 'A', 1), (1, 'a', 2)",
                "create view v as select id from padre",
            ],
        }
    }

    async fn differ(a: &mut Side<'_>, b: &mut Side<'_>, what: &str) -> usize {
        let s = compare::shape(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, None).await.unwrap_or_else(|m| panic!("{what}: {m}"));
        // Al revés, en SQLite faltan el trigger y la función que no pudieron llegar, y la función `f`, escrita en SQL, volvería de MySQL en PL/pgSQL
        let lost = [("my→li", "drop", "tg"), ("pg→li", "drop", "f"), ("pg→my", "change", "f")];
        let turned = |i: &Item| what.ends_with("al revés") && i.kind != "table" && lost.iter().any(|l| what.starts_with(l.0) && (i.status, i.name.split('(').next().unwrap()) == (l.1, l.2));
        let mut n = s.items.iter().filter(|i| !turned(i)).count();
        for i in &s.items {
            println!("{what}: {} {} {:?}", i.status, i.name, i.diffs);
        }
        for (x, y) in &s.tables {
            if s.items.iter().any(|i| i.name == *y && i.status == "add") {
                continue;
            }
            let d = rows(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, x, y, None, None).await.unwrap_or_else(|m| panic!("{what} {y}: {m}"));
            if d.add + d.change + d.drop > 0 {
                println!("{what}: filas de {y}: {d:?}");
                n += 1;
            }
        }
        n
    }
    async fn level(a: &mut Side<'_>, b: &mut Side<'_>, what: &str) {
        let s = compare::shape(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, None).await.unwrap();
        let bad: Vec<_> = s.items.iter().filter(|i| i.stmts.is_empty()).map(|i| (&i.name, &i.note)).collect();
        assert!(bad.is_empty(), "{what}: {bad:?}");
        let st: Vec<Stmt> = s.items.into_iter().flat_map(|i| i.stmts).collect();
        let show = st.iter().map(|s| s.sql.clone()).collect::<Vec<_>>().join(";\n");
        sync(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, st, &whole(&s.tables), None, &|_| Ok(())).await.unwrap_or_else(|m| panic!("{what}: {m}\n{show}"));
        assert_eq!(differ(a, b, what).await, 0, "{what}: sigue habiendo diferencias\n{show}");
    }

    /// Copia recién hecha, al derecho y al revés; cambios en B y en A; y base vacía.
    async fn tour(x: &str, y: &str) {
        let (na, nb) = (format!("{x}_{y}_a"), format!("{x}_{y}_b"));
        let (Some((mut ca, da)), Some((mut cb, db))) = (fresh(x, &na).await, fresh(y, &nb).await) else { return };
        all(&mut ca, &seed(x)).await;
        let (mut a, mut b) = (Side { db: &da, c: &mut ca }, Side { db: &db, c: &mut cb });
        let o: transfer::Options = serde_json::from_str(r#"{"only":[],"structure":true,"data":true,"exists":"append","create":false,"dry":false}"#).unwrap();
        transfer::copy(&mut a, &mut b, &o, &std::env::temp_dir(), &Default::default(), &|_| Ok(())).await.unwrap_or_else(|m| panic!("{x}→{y}: {m:?}"));
        b.prepare().await.unwrap();
        // La copia no lleva vistas, triggers ni rutinas
        let s = compare::shape(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, None).await.unwrap();
        let mut got: Vec<_> = s.items.iter().map(|i| (i.kind, i.status)).collect();
        got.sort();
        let mut want = vec![("view", "add")];
        want.extend(match x { "my" | "ma" if y != "li" => Some(("trigger", "add")), "pg" if y != "li" => Some(("function", "add")), _ => None });
        want.sort();
        assert_eq!(got, want, "{x}→{y}: {:?}", s.items);
        level(&mut a, &mut b, &format!("{x}→{y} vista")).await;
        assert_eq!(differ(&mut b, &mut a, &format!("{x}→{y} al revés")).await, 0);

        // Cambios en B: todo vuelve a quedar como en A
        let q = |s: &str| sql_name(b.c.engine(), if y == "pg" { "public" } else { "" }, s);
        let mut l = vec![
            format!("alter table {} add column extra int", q("padre")), format!("alter table {} add column otra varchar(9) default 'z'", q("hija")),
            format!("update {} set nombre = 'cambiado' where nombre = 'b'", q("padre")), format!("delete from {}", q("hija")), format!("insert into {} values (9, 'más')", q("suelta")),
            format!("create table {} (id int primary key)", q("sobra")), format!("create index k_nuevo on {} (a)", if y == "li" { "suelta".into() } else { q("suelta") }),
        ];
        l.extend(match y {
            "li" => vec!["drop index k_padre".to_string(), "alter table hija drop column notas".into()],
            "pg" => vec!["drop index k_padre".into(), "alter table hija drop column notas".into(), "alter table hija alter column activo drop default".into(), "alter table hija alter column activo type smallint using activo::int".into(), "alter table hija alter column creado type date".into()],
            _ => vec!["alter table suelta modify t varchar(3) not null default 'q'".into(), "alter table hija drop column notas, modify activo int null, modify creado date null, modify dia date not null default '2000-01-01'".into()],
        });
        if y == "my" || y == "ma" {
            l.insert(4, format!("delete from {} where t is null", q("suelta")));
        }
        all(b.c, &l.iter().map(String::as_str).collect::<Vec<_>>()).await;
        level(&mut a, &mut b, &format!("{x}→{y} tras cambiar B")).await;

        // Cambios en A
        let q = |s: &str| sql_name(a.c.engine(), if x == "pg" { if s == "suelta" { "otro" } else { "public" } } else { "" }, s);
        let mut l = vec![format!("alter table {} add column nueva varchar(12) default 'ab'", q("padre")), format!("alter table {} add column nota2 decimal(9,2)", q("hija")), format!("update {} set nota2 = 1.25", q("hija")), format!("insert into {} values (7, 'ocho')", q("suelta")), format!("create table {} (id int primary key, t varchar(5))", q("nace")), format!("insert into {} values (1, 'uno')", q("nace"))];
        l.extend(match x {
            "li" => vec!["insert into padre (id, nombre) values (900, 'z')".to_string(), "update hija set corto = 'larguísimo'".into(), "drop index k_padre".into(), "create unique index u_dia on hija (dia)".into()],
            "pg" => vec!["alter type animo add value 'regular'".into(), "insert into padre (nombre, animo) values ('z', 'regular')".into(), "alter table hija alter column precio type numeric(15,5), alter column hora set default '01:00:00', alter column activo drop not null".into(), "update hija set activo = null, precio = 1.23456".into(), "alter table hija drop constraint hija_padre_id_fkey, add foreign key (padre_id) references padre (id) on delete cascade".into(), "drop index k_padre".into(), "insert into larga values (repeat('k', 300), 3)".into()],
            _ => vec!["alter table padre modify estado enum('alta','nuevo','baja','it''s') default 'nuevo'".into(), "insert into padre (nombre, estado) values ('z', 'nuevo')".into(), "alter table hija drop foreign key fk_p, add constraint fk_q foreign key (padre_id) references padre (id) on delete set null, modify precio decimal(15,5), modify activo tinyint(1) null, add unique key u_hora (hora)".into(), "update hija set activo = null, precio = 1.23456".into()],
        });
        all(a.c, &l.iter().map(String::as_str).collect::<Vec<_>>()).await;
        level(&mut a, &mut b, &format!("{x}→{y} tras cambiar A")).await;
        assert_eq!(differ(&mut b, &mut a, &format!("{x}→{y} final al revés")).await, 0);

        // Una base que nació en el otro motor también se puede igualar
        let nc = format!("{x}_{y}_c");
        let (mut cc, dc) = fresh(y, &nc).await.unwrap();
        all(&mut cc, &seed(y)).await;
        all(&mut cc, &["drop view v", "update hija set dia = null"]).await;
        level(&mut a, &mut Side { db: &dc, c: &mut cc }, &format!("{x}→{y} base propia")).await;
        drop((ca, cb, cc));
        clean(x, &na).await;
        clean(y, &nb).await;
        clean(y, &nc).await;
    }

    /// Filas elegidas y diferencias de una en una, con todas las parejas de motores, también iguales.
    async fn pieces(x: &str, y: &str) {
        let (na, nb) = (format!("p_{x}_{y}_a"), format!("p_{x}_{y}_b"));
        let (Some((mut ca, da)), Some((mut cb, db))) = (fresh(x, &na).await, fresh(y, &nb).await) else { return };
        row_picks(&mut ca, &da, &mut cb, &db).await;
        if x != y {
            for c in [&mut ca, &mut cb] {
                all(c, &["drop table comp", "drop table txt", "drop table libre", "drop table muchas"]).await;
            }
            all(&mut ca, &["create table padre (id int primary key)", "create table t (id int primary key, nueva varchar(9) default 'n', nombre varchar(60) not null, monto decimal(10,2), padre_id int, constraint fk_t foreign key (padre_id) references padre (id))", "create index ix on t (nombre)", "create index ix_n on t (nueva)",
                "create table falta (id int primary key, a varchar(9) not null default 'q', b int, padre_id int, constraint fk_f foreign key (padre_id) references padre (id))", "create index ix_f on falta (a)", "create index ix_b on falta (b)"]).await;
            let int = if x == "li" { "bigint" } else { "int" }; // los enteros de SQLite son de 64 bits
            all(&mut cb, &[&format!("create table padre (id {int} primary key)"), &format!("create table t (id int, vieja int, nombre varchar(40), monto varchar(20), padre_id {int})"), "create index kb on t (monto)", "insert into t values (1, 11, 'uno', '1.5', null), (2, 22, null, null, null)"]).await;
            let (mut a, mut b) = (Side { db: &da, c: &mut ca }, Side { db: &db, c: &mut cb });
            let s = compare::shape(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, None).await.unwrap();
            let at = |n: &str| s.tables.iter().find(|t| t.1 == n).unwrap().clone();
            choose(&mut a, &mut b, &at("t"), &[("column", "nueva"), ("index", "ix_n"), ("index", "kb")]).await;
            assert_eq!(b.c.texts("select vieja from t order by 1").await.unwrap(), [[Some("11".to_string())], [Some("22".into())]]);
            let old = [Only { schema: at("t").0, name: "t".into(), parts: vec![("column".into(), "nueva".into())] }];
            assert!(compare::shape(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, Some(&old)).await.unwrap_err().contains("cambió desde que se comparó"));
            one_by_one(&mut a, &mut b, &at("t")).await;
            assert_eq!(b.c.texts("select id from t").await.unwrap().len(), 2);
            let mut some = vec![("column", "id"), ("column", "a"), ("primary", ""), ("index", "ix_f")];
            if x == "my" || x == "ma" {
                some.extend([("column", "padre_id"), ("index", "fk_f"), ("fk", "fk_f")]); // el índice lo pone MySQL con la relación
            }
            choose(&mut a, &mut b, &at("falta"), &some).await;
            one_by_one(&mut a, &mut b, &at("falta")).await;
        }
        drop((ca, cb));
        clean(x, &na).await;
        clean(y, &nb).await;
    }

    /// MySQL no deja quitar el índice en que se apoya una relación: elegir solo ese índice trae el de repuesto, y al revés no falla.
    #[tokio::test]
    async fn support_index() {
        let (Some((mut ca, da)), Some((mut cb, db))) = (fresh("li", "sup_a").await, fresh("my", "sup_b").await) else { return };
        let l = ["create table padre (id int primary key)", "create table t (id int primary key, padre_id int, n int, constraint fk_s foreign key (padre_id) references padre (id))"];
        all(&mut ca, &l).await;
        all(&mut cb, &[l[0], "create table t (id int primary key, padre_id int, n int, key k2 (padre_id, n), constraint fk_s foreign key (padre_id) references padre (id))"]).await;
        let (mut a, mut b) = (Side { db: &da, c: &mut ca }, Side { db: &db, c: &mut cb });
        let s = compare::shape(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, None).await.unwrap();
        let t = s.tables.iter().find(|t| t.1 == "t").unwrap().clone();
        let extra = s.items[0].diffs.iter().find(|d| d.a.is_some()).unwrap().name.clone();
        let only = |n: &str| [Only { schema: t.0.clone(), name: "t".into(), parts: vec![("index".into(), n.into())] }];
        let s = compare::shape(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, Some(&only(&extra))).await.unwrap();
        assert!(s.items[0].stmts.len() == 1 && !s.items[0].stmts[0].sql.contains("DROP"), "{:?}", s.items);
        let s = compare::shape(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, Some(&only("k2"))).await.unwrap();
        assert_eq!(s.items[0].diffs.len(), 1);
        sync(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, s.items.into_iter().flat_map(|i| i.stmts).collect(), &[], None, &|_| Ok(())).await.unwrap();
        assert_eq!(differ(&mut a, &mut b, "índice de apoyo").await, 0);
        drop((ca, cb));
        clean("my", "sup_b").await;
    }

    #[test]
    fn cut_types() {
        let no = Enums::new();
        for (e, was, now, want) in [
            (Engine::Mysql, "decimal(10,4)", "decimal(10,2)", true), (Engine::Mysql, "decimal(10,2)", "decimal(12,2)", false), (Engine::Mysql, "bigint", "int", true),
            (Engine::Mysql, "int", "bigint", false), (Engine::Mysql, "int", "int unsigned", true), (Engine::Mysql, "datetime", "date", true), (Engine::Mysql, "date", "datetime", false),
            (Engine::Mysql, "double", "int", true), (Engine::Mysql, "varchar(60)", "varchar(20)", true), (Engine::Mysql, "text", "tinytext", true), (Engine::Mysql, "varchar(20)", "text", false),
            (Engine::Mysql, "int", "varchar(5)", true), (Engine::Mysql, "datetime(3)", "datetime", true),
            (Engine::Postgres, "numeric(10,4)", "numeric(10,2)", true), (Engine::Postgres, "bigint", "integer", true), (Engine::Postgres, "text", "character varying(20)", true),
            (Engine::Postgres, "timestamp without time zone", "date", true), (Engine::Postgres, "character varying(20)", "text", false), (Engine::Postgres, "integer", "bigint", false),
            (Engine::Sqlite, "varchar(60)", "varchar(20)", false), (Engine::Sqlite, "text", "integer", true),
        ] {
            assert_eq!(cuts(e, was, now, &no), want, "{e:?} {was} -> {now}");
        }
    }

    /// Las mismas protecciones entre motores distintos.
    #[tokio::test]
    async fn mixed_guards() {
        for (x, y) in [("li", "pg"), ("pg", "my"), ("my", "li"), ("li", "my"), ("my", "pg"), ("pg", "li")] {
            let (na, nb) = (format!("{x}_{y}_ga"), format!("{x}_{y}_gb"));
            let (Some((mut ca, da)), Some((mut cb, db))) = (fresh(x, &na).await, fresh(y, &nb).await) else { continue };
            all(&mut ca, &["create table libre (x int, v varchar(20), d decimal(10,2))", "insert into libre values (1, 'a', 1.5), (1, 'a', 1.5), (2, 'É', null)", "create table usa (id int primary key, d decimal(10,2))",
                "create table nueva (id int primary key)", "create table nieta (id int primary key, n int, constraint fk_n foreign key (n) references nueva (id))"]).await;
            all(&mut cb, &["create table libre (x int, v varchar(20), d decimal(10,2), nota varchar(9))", "insert into libre values (1, 'a', 1.5, 'n1'), (1, 'a', 1.5, 'n2'), (1, 'a', 1.5, 'n3'), (2, 'é', null, 'n4')", "create table usa (id int primary key, d decimal(10,4), vieja int)", "create index k_vieja on usa (vieja)"]).await;
            let (mut a, mut b) = (Side { db: &da, c: &mut ca }, Side { db: &db, c: &mut cb });
            macro_rules! two { () => { (Side { db: a.db, c: &mut *a.c }, Side { db: b.db, c: &mut *b.c }) }; }
            let (p, q) = two!();
            let s = compare::shape(p, q, None).await.unwrap();
            let sch = s.tables[0].0.clone();
            let of = |n: &str| s.items.iter().find(|i| i.name == n).unwrap();
            if y != "li" {
                assert!(of("usa").diffs.iter().any(|d| d.name == "d" && d.loses), "{x}→{y}: {:?}", of("usa").diffs);
            }
            assert_eq!(of("nieta").diffs.iter().find_map(|d| d.needs.clone()), Some(Need::new("table", &sch, "nueva")), "{x}→{y}");
            let (p, q) = two!();
            let m = sync(p, q, of("nieta").stmts.clone(), &[], None, &|_| Ok(())).await.unwrap_err();
            assert!(m.contains("«nueva»") && m.contains("No se cambió nada"), "{x}→{y}: {m}");
            let only = [Only { schema: sch.clone(), name: "usa".into(), parts: vec![("column".into(), "vieja".into())] }];
            let (p, q) = two!();
            assert!(compare::shape(p, q, Some(&only)).await.unwrap_err().contains("«vieja»"), "{x}→{y}");
            let (p, q) = two!();
            assert_eq!(rows(p, q, &sch, "libre", None, None).await.unwrap().loses, ["nota"], "{x}→{y}");
            let (p, q) = two!();
            sync(p, q, vec![], &whole(&[(sch.clone(), "libre".into())]), None, &|_| Ok(())).await.unwrap_or_else(|m| panic!("{x}→{y}: {m}"));
            let r = b.c.texts("select nota from libre").await.unwrap();
            assert_eq!((r.len(), r.iter().filter(|r| r[0].is_some()).count()), (3, 2), "{x}→{y}: {r:?}");
            assert_eq!(differ_rows(&mut a, &mut b, &sch).await, 0);
            drop((ca, cb));
            clean(x, &na).await;
            clean(y, &nb).await;
        }
    }

    /// Vistas en las seis direcciones: se crean, se sustituyen y se quitan, y al volver a comparar no queda nada.
    #[tokio::test]
    async fn mixed_views() {
        for (x, y) in [("li", "pg"), ("pg", "my"), ("my", "li"), ("li", "my"), ("my", "pg"), ("pg", "li")] {
            let (na, nb) = (format!("{x}_{y}_va"), format!("{x}_{y}_vb"));
            let (Some((mut ca, da)), Some((mut cb, db))) = (fresh(x, &na).await, fresh(y, &nb).await) else { continue };
            let cli = "create table cli (id int primary key, nombre varchar(40) not null, puntos int)";
            all(&mut ca, &[cli, "create table ped (id int primary key, cli_id int, total decimal(10,2), extra int)", "create table nueva (id int primary key, n int)",
                "insert into cli values (1, 'Ana', 5), (2, 'Beto', null)", "insert into ped values (1, 1, 10.50, 1), (2, 1, 2.25, 2), (3, 2, 1.00, 3)", "insert into nueva values (1, 7)",
                "create view a_igual as select id, nombre from cli where puntos > 1",
                "create view cambia as select c.id, c.nombre, coalesce(c.puntos, 0) as p from cli c",
                "create view suma as select cli_id, sum(total) as t, count(*) as n from ped group by cli_id",
                "create view de_suma as select c.nombre, s.t from cli c join suma s on s.cli_id = c.id",
                "create view con_extra as select p.id, p.extra from ped p", "create view de_nueva as select n.id, n.n from nueva n",
                match x { "li" => "create view rara as select id, julianday('now') as j from cli", "pg" => "create materialized view rara as select id from cli", _ => "create view rara as select id, uuid_short() as j from cli" }]).await;
            all(&mut cb, &[cli, "create table ped (id int primary key, cli_id int, total decimal(10,4))", "create view a_igual as select id, nombre from cli where puntos > 1", "create view cambia as select id from cli", "create view sobra as select id from cambia"]).await;
            let (mut a, mut b) = (Side { db: &da, c: &mut ca }, Side { db: &db, c: &mut cb });
            macro_rules! two { () => { (Side { db: a.db, c: &mut *a.c }, Side { db: b.db, c: &mut *b.c }) }; }
            let (p, q) = two!();
            let s = compare::shape(p, q, None).await.unwrap();
            let l: Vec<_> = s.items.iter().filter(|i| i.kind == "view").map(|i| (i.name.as_str(), i.status)).collect();
            let mut want = vec![("cambia", "change"), ("con_extra", "add"), ("de_nueva", "add"), ("de_suma", "add"), ("suma", "add"), ("sobra", "drop")];
            let mut got = l.clone();
            (want.sort(), got.sort());
            assert_eq!(got, want, "{x}→{y}: {:#?}", s.items);
            let rara = s.skipped.iter().find(|k| k.name == "rara").unwrap();
            assert!(rara.side == "a" && rara.why.as_ref().unwrap().starts_with("No se traduce porque "), "{rara:?}");
            let of = |n: &str| s.items.iter().find(|i| i.name == n).unwrap();
            let sch = s.tables[0].0.clone();
            let need = |kind, n: &str| Some(Need::new(kind, &sch, n));
            assert_eq!((of("de_nueva").diffs[0].needs.clone(), of("de_suma").diffs[0].needs.clone(), of("suma").diffs[0].needs.clone()), (need("table", "nueva"), need("view", "suma"), None), "{x}→{y}");
            // Lo que usa y no está marcado
            for (n, lacks) in [("de_nueva", "«nueva»"), ("de_suma", "«suma»"), ("con_extra", "«ped.extra»")] {
                let (p, q) = two!();
                let m = sync(p, q, of(n).stmts.clone(), &[], None, &|_| Ok(())).await.unwrap_err();
                assert!(m.contains(lacks) && m.contains("No se cambió nada"), "{x}→{y}: {m}");
            }
            // Una tabla con vistas encima
            let (p, q) = two!();
            sync(p, q, [of("suma").stmts.clone(), of("de_suma").stmts.clone()].concat(), &[], None, &|_| Ok(())).await.unwrap_or_else(|m| panic!("{x}→{y}: {m}"));
            level(&mut a, &mut b, &format!("{x}→{y} vistas")).await;
            for (q, n) in [("select * from de_suma", 2), ("select * from con_extra", 3), ("select * from de_nueva", 1), ("select * from a_igual", 1)] {
                assert_eq!(b.c.texts(q).await.unwrap().len(), n, "{x}→{y}: {q}");
            }
            drop((ca, cb));
            clean(x, &na).await;
            clean(y, &nb).await;
        }
    }

    /// Un trigger «después de» que apunta `what` en la tabla log.
    fn trigger(k: &str, name: &str, event: &str, table: &str, what: &str) -> Vec<String> {
        match k {
            "li" => vec![format!("create trigger {name} after {event} on {table} begin insert into log (txt) values ({what}); end")],
            "pg" => vec![format!("create function {name}_fn() returns trigger language plpgsql as $$ begin insert into log (txt) values ({what}); return new; end $$"), format!("create trigger {name} after {event} on {table} for each row execute function {name}_fn()")],
            _ => vec![format!("create trigger {name} after {event} on {table} for each row insert into log (txt) values ({what})")],
        }
    }
    /// Un texto y un número, unidos como lo hace cada motor.
    fn tag(k: &str, s: &str, n: &str) -> String {
        if k == "li" { format!("'{s}' || {n}") } else { format!("concat('{s}', {n})") }
    }

    /// Triggers y rutinas en las seis direcciones.
    #[tokio::test]
    async fn mixed_programs() {
        for (x, y) in [("li", "pg"), ("pg", "my"), ("my", "li"), ("li", "my"), ("my", "pg"), ("pg", "li")] {
            let (na, nb) = (format!("{x}_{y}_ta"), format!("{x}_{y}_tb"));
            let (Some((mut ca, da)), Some((mut cb, db))) = (fresh(x, &na).await, fresh(y, &nb).await) else { continue };
            let what = format!("{x}→{y}");
            let run = |l: Vec<Vec<String>>| l.into_iter().flatten().collect::<Vec<_>>();
            let one = |s: &str| vec![s.to_string()];
            let proc = |k: &str, w: &str| one(&match k {
                "pg" => format!("create procedure p_log(v int) language plpgsql as $$ begin insert into log (txt) values (concat('{w}', v)); end $$"),
                _ => format!("create procedure p_log(v int) insert into log (txt) values (concat('{w}', v))"),
            });
            let func = |k: &str, n: &str| one(&if k == "pg" { format!("create function {n}(a int) returns int language plpgsql immutable as $$ begin return a + 1; end $$") } else { format!("create function {n}(a int) returns int deterministic return a + 1") });
            let log = "create table log (txt varchar(60))";
            let mut l = vec![one("create table item (id int primary key, n int, extra int)"), one(log), one("create table nueva (id int primary key, n int)"),
                one("insert into item values (1, 5, 1), (2, 6, 2)"), one("insert into nueva values (1, 1)"), one("insert into log values ('viejo')"),
                trigger(x, "cambia", "insert", "item", &tag(x, "C", "new.id")), trigger(x, "nuevo", "insert", "nueva", &tag(x, "N", "new.id")), trigger(x, "con_extra", "insert", "item", &tag(x, "E", "new.extra")),
                trigger(x, "raro", "insert", "item", match x { "li" => "julianday('now')", "pg" => "pg_backend_pid()::text", _ => "uuid_short()" })];
            if x == "pg" {
                l.push(trigger(x, "multi", "insert or update", "item", &tag(x, "M", "new.id")));
            }
            if x != "li" {
                l.extend([func(x, "f_suma"), proc(x, "P"), trigger(x, "usa_f", "insert", "item", &tag(x, "F", "f_suma(new.id)"))]);
            }
            all(&mut ca, &run(l).iter().map(String::as_str).collect::<Vec<_>>()).await;
            let mut l = vec![one("create table item (id int primary key, n int, vieja int)"), one(log),
                trigger(y, "cambia", "insert", "item", &tag(y, "Z", "new.id")), trigger(y, "sobra", "insert", "item", &tag(y, "S", "new.vieja")), trigger(y, "raro", "insert", "item", "'R'")];
            if y != "li" {
                l.extend([proc(y, "Q"), func(y, "sobra_f")]);
            }
            all(&mut cb, &run(l).iter().map(String::as_str).collect::<Vec<_>>()).await;
            let (mut a, mut b) = (Side { db: &da, c: &mut ca }, Side { db: &db, c: &mut cb });
            macro_rules! two { () => { (Side { db: a.db, c: &mut *a.c }, Side { db: b.db, c: &mut *b.c }) }; }
            let (p, q) = two!();
            let s = compare::shape(p, q, None).await.unwrap_or_else(|m| panic!("{what}: {m}"));
            let sub = |s: &str| s.split('(').next().unwrap().to_string();
            let mut got: Vec<_> = s.items.iter().filter(|i| i.kind != "table").map(|i| (sub(&i.name), i.status)).collect();
            let mut want = vec![("cambia", "change"), ("nuevo", "add"), ("con_extra", "add"), ("sobra", "drop")];
            if x == "pg" {
                want.push(("multi", "add"));
            }
            if x != "li" && y != "li" {
                want.extend([("usa_f", "add"), ("f_suma", "add"), ("p_log", "change")]);
            }
            if x == "li" {
                want.push(("p_log", "drop"));
            }
            if y != "li" {
                want.push(("sobra_f", "drop"));
            }
            let mut want: Vec<_> = want.into_iter().map(|w| (w.0.to_string(), w.1)).collect();
            (want.sort(), got.sort());
            assert_eq!(got, want, "{what}: {:#?}\n{:#?}", s.items, s.skipped);
            for side in ["a", "b"] {
                assert!(s.skipped.iter().any(|k| k.side == side && k.name == "raro" && k.why.is_some()), "{what}: {:?}", s.skipped);
            }
            if y == "li" {
                assert!(["f_suma", "p_log"].iter().all(|n| s.skipped.iter().any(|k| sub(&k.name) == *n && k.why.as_ref().is_some_and(|w| w.contains("SQLite")))), "{what}: {:?}", s.skipped);
            }
            let of = |n: &str| s.items.iter().find(|i| sub(&i.name) == n).unwrap();
            let sch = s.tables[0].0.clone();
            assert_eq!(of("nuevo").diffs[0].needs, Some(Need::new("table", &sch, "nueva")), "{what}");
            assert_eq!(of("con_extra").diffs[0].needs, Some(Need { column: Some("extra".into()), ..Need::new("table", &sch, "item") }), "{what}");
            // Lo que falta, o lo que en B aún lo usa
            let mut no = vec![("nuevo", "«nueva»"), ("con_extra", "«item.extra»"), ("item", "sobra")];
            if x != "li" && y != "li" {
                assert_eq!(of("usa_f").diffs[0].needs.as_ref().map(|n| (n.kind, sub(&n.name))), Some(("function", "f_suma".into())), "{what}");
                no.push(("usa_f", "f_suma"));
            }
            for (n, lacks) in no {
                let (p, q) = two!();
                let m = sync(p, q, of(n).stmts.clone(), &[], None, &|_| Ok(())).await.expect_err(&format!("{what}: {n}"));
                assert!(m.contains(lacks) && m.contains("No se cambió nada"), "{what} {n}: {m}");
            }
            // Todo a la vez, con las filas: ningún trigger apunta nada mientras se copian
            let mode = if y == "my" { b.prepare().await.unwrap(); b.c.texts("select @@session.sql_mode").await.unwrap() } else { vec![] };
            level(&mut a, &mut b, &format!("{what} programas")).await;
            if y == "my" {
                assert_eq!(b.c.texts("select @@session.sql_mode").await.unwrap(), mode);
            }
            let logs = |r: Vec<Vec<Option<String>>>| { let mut l: Vec<String> = r.into_iter().map(|r| r[0].clone().unwrap()).collect(); l.sort(); l };
            assert_eq!(logs(b.c.texts("select txt from log").await.unwrap()), ["viejo"], "{what}");
            all(b.c, &["delete from log", "insert into item values (50, 1, 7)", "insert into nueva values (60, 1)"]).await;
            let mut want = vec!["C50", "E7", "N60", "R"];
            if x == "pg" {
                want.push("M50");
            }
            if x != "li" && y != "li" {
                want.push("F51");
                all(b.c, &["call p_log(3)"]).await;
                want.push("P3");
            }
            want.sort();
            assert_eq!(logs(b.c.texts("select txt from log").await.unwrap()), want, "{what}");
            if x == "pg" {
                all(b.c, &["delete from log", "update item set n = 9 where id = 50"]).await;
                assert_eq!(logs(b.c.texts("select txt from log").await.unwrap()), ["M50"], "{what}");
            }
            if y == "pg" {
                let left = logs(b.c.texts("select proname::text from pg_proc where pronamespace = 'public'::regnamespace and proname in ('sobra_fn', 'cambia_fn', 'raro_fn')").await.unwrap());
                assert_eq!(left, ["raro_fn"], "{what}");
            }
            drop((ca, cb));
            clean(x, &na).await;
            clean(y, &nb).await;
        }
    }

    /// Funciones compartidas, vistas encima, nombres repetidos, cascadas y un fallo a medias.
    #[tokio::test]
    async fn program_corners() {
        let shape = async |a: &mut Side<'_>, b: &mut Side<'_>| compare::shape(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, None).await.unwrap();
        let go = async |a: &mut Side<'_>, b: &mut Side<'_>, l: Vec<Stmt>| sync(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, l, &[], None, &|_| Ok(())).await;
        fn of<'a>(s: &'a compare::Shape, n: &str) -> &'a Item {
            s.items.iter().find(|i| i.name.split('(').next() == Some(n)).unwrap_or_else(|| panic!("{n}: {:#?} {:#?}", s.items, s.skipped))
        }
        let ev = "create event ev on schedule every 1 day disable do delete from t";
        let event = |s: &compare::Shape, side: &str| s.skipped.iter().any(|k| k.side == side && k.kind == "event" && k.why.as_ref().is_some_and(|w| w.contains("evento programado"))) && !s.items.iter().any(|i| i.name == "ev");
        // Hacia PostgreSQL
        let (Some((mut ca, da)), Some((mut cb, db))) = (fresh("my", "cor_a").await, fresh("pg", "cor_b").await) else { return };
        let t = "create table t (id int primary key, n int)";
        all(&mut ca, &[t, "create function f(a int) returns int deterministic return a + 2", "create view v as select id, f(n) as m from t", "create view rara as select uuid_short() as j from t", ev]).await;
        let mut l = vec![t.to_string(), "create function f(a int) returns int language sql immutable as $$ select a + 1 $$".into(), "create view v as select id, f(n) as m from t".into(), "create view rara as select id from t".into(),
            "create function g(a int) returns int language sql immutable as $$ select a $$".into(), "create view usa_g as select g(n) as m from t".into(),
            "create function doble() returns trigger language plpgsql as $$ begin new.n = 1; return new; end $$".into()];
        l.extend(["uno", "dos"].map(|n| format!("create trigger {n} before insert on t for each row execute function doble()")));
        all(&mut cb, &l.iter().map(String::as_str).collect::<Vec<_>>()).await;
        let (mut a, mut b) = (Side { db: &da, c: &mut ca }, Side { db: &db, c: &mut cb });
        let s = shape(&mut a, &mut b).await;
        assert!(!s.items.iter().any(|i| i.name == "rara" || i.name.starts_with("doble")), "{:#?}", s.items);
        assert!(event(&s, "a"), "{:?}", s.skipped);
        assert_eq!(s.skipped.iter().filter(|k| k.name == "rara" && k.why.is_some()).count(), 2);
        let m = go(&mut a, &mut b, of(&s, "g").stmts.clone()).await.unwrap_err();
        assert!(m.contains("usa_g") && m.contains("No se cambió nada"), "{m}");
        go(&mut a, &mut b, of(&s, "f").stmts.clone()).await.unwrap();
        all(b.c, &["alter table t disable trigger all", "insert into t values (1, 5)", "alter table t enable trigger all"]).await;
        assert_eq!(b.c.texts("select m from v").await.unwrap()[0][0].as_deref(), Some("7"));
        let left = "select count(*) from pg_proc where proname = 'doble'";
        go(&mut a, &mut b, of(&s, "uno").stmts.clone()).await.unwrap();
        assert_eq!(b.c.texts(left).await.unwrap()[0][0].as_deref(), Some("1"));
        let s = shape(&mut a, &mut b).await;
        go(&mut a, &mut b, of(&s, "dos").stmts.clone()).await.unwrap();
        assert_eq!(b.c.texts(left).await.unwrap()[0][0].as_deref(), Some("0"));
        level(&mut a, &mut b, "rincones pg").await;
        drop((ca, cb));

        // Hacia MySQL
        let (mut ca, da) = fresh("pg", "cor_b").await.unwrap();
        let (mut cb, db) = fresh("my", "cor_a").await.unwrap();
        let log = "create table log (txt varchar(60))";
        let mut l = vec!["create table p (id int primary key)".to_string(), "create table t (id int primary key, n int, constraint fk_t foreign key (n) references p (id) on delete cascade)".into(), log.into(),
            "create function f(a int) returns int language sql immutable as $$ select a + 1 $$".into(), "create function f(a text) returns int language sql immutable as $$ select 1 $$".into(),
            "create function apunta(a int) returns int language plpgsql as $$ begin insert into log (txt) values ('x'); return a; end $$".into()];
        l.extend(trigger("pg", "tg", "delete", "t", "'a'"));
        all(&mut ca, &l.iter().map(String::as_str).collect::<Vec<_>>()).await;
        let old = trigger("my", "tg", "delete", "t", "'b'");
        all(&mut cb, &[&l[0], &l[1], log, &old[0], ev]).await;
        let (mut a, mut b) = (Side { db: &da, c: &mut ca }, Side { db: &db, c: &mut cb });
        let s = shape(&mut a, &mut b).await;
        assert!(event(&s, "b"), "{:?}", s.skipped);
        assert!(of(&s, "tg").note.contains("cascada"), "{}", of(&s, "tg").note);
        assert_eq!((s.items.iter().filter(|i| i.name.starts_with("f(")).count(), s.skipped.iter().filter(|k| k.name.starts_with("f(")).count()), (0, 2), "{:#?} {:#?}", s.items, s.skipped);
        let shy = b.c.texts("select @@log_bin and not @@log_bin_trust_function_creators").await.unwrap()[0][0].as_deref() == Some("1");
        println!("log_bin: {shy}; {}", of(&s, "apunta").note);
        assert_eq!(of(&s, "apunta").note.starts_with("El servidor de destino la va a rechazar"), shy);
        // Un fallo a medias devuelve el trigger de antes y el modo de la sesión
        b.prepare().await.unwrap();
        let mode = b.c.texts("select @@session.sql_mode, @@session.time_zone").await.unwrap();
        let mut l = of(&s, "tg").stmts.clone();
        l.iter_mut().filter(|s| s.phase == 9 && !s.sql.is_empty()).for_each(|s| s.sql = "create trigger tg nada".into());
        go(&mut a, &mut b, l).await.unwrap_err();
        assert_eq!(b.c.texts("select @@session.sql_mode, @@session.time_zone").await.unwrap(), mode);
        assert!(b.c.texts("select ACTION_STATEMENT from information_schema.TRIGGERS where TRIGGER_SCHEMA = database()").await.unwrap()[0][0].as_ref().unwrap().contains("'b'"));
        go(&mut a, &mut b, of(&s, "tg").stmts.clone()).await.unwrap();
        assert!(!shape(&mut a, &mut b).await.items.iter().any(|i| i.name == "tg"));
        drop((ca, cb));
        clean("my", "cor_a").await;
        clean("pg", "cor_b").await;
    }

    async fn differ_rows(a: &mut Side<'_>, b: &mut Side<'_>, sch: &str) -> usize {
        let d = rows(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, sch, "libre", None, None).await.unwrap();
        d.add + d.change + d.drop
    }

    #[tokio::test]
    async fn mixed_pieces() {
        for x in PAIRS {
            for y in PAIRS {
                println!("== {x}→{y}");
                pieces(x, y).await;
            }
        }
    }

    #[tokio::test]
    async fn mixed_all() {
        let only = std::env::var("CASTORSIN_PAIR").unwrap_or_default();
        for x in PAIRS {
            for y in PAIRS {
                let kind = |k: &str| if k == "ma" { "my".to_string() } else { k.to_string() };
                if kind(x) != kind(y) && (only.is_empty() || only == format!("{x}-{y}")) {
                    tour(x, y).await;
                }
            }
        }
    }

    /// Tabla grande: compara, copia, vuelve a comparar y se detiene sin dejar nada a medias. Tarda: solo si se pide.
    #[tokio::test]
    #[ignore]
    async fn mixed_big() {
        let n = 300_000;
        let (mut ca, da) = fresh("pg", "big_a").await.unwrap();
        let (mut cb, db) = fresh("my", "big_b").await.unwrap();
        all(&mut ca, &["create table t (id int primary key, a text, b numeric(12,2), c timestamptz)", &format!("insert into t select g, 'fila ' || g, g / 7.0, timestamptz '2020-01-01' + g * interval '1 second' from generate_series(1, {n}) g")]).await;
        let (mut a, mut b) = (Side { db: &da, c: &mut ca }, Side { db: &db, c: &mut cb });
        let s = compare::shape(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, None).await.unwrap();
        let st: Vec<Stmt> = s.items.into_iter().flat_map(|i| i.stmts).collect();
        let t = std::time::Instant::now();
        let stop = |s: String| if s.contains("200.0") { Err("Se detuvo antes de terminar.".into()) } else { Ok(()) };
        let r = sync(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, st, &whole(&s.tables), None, &stop).await;
        println!("detenida a los {:?}: {r:?}", t.elapsed());
        assert!(r.unwrap_err().contains("Se detuvo"));
        assert_eq!(b.c.texts("select count(*) from t").await.unwrap()[0][0].as_deref(), Some("0"));
        // También con la escritura ya empezada
        let stop = |s: String| if s.starts_with("Copiando t: 50.000") { Err("Se detuvo antes de terminar.".into()) } else { Ok(()) };
        let r = sync(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, vec![], &whole(&s.tables), None, &stop).await;
        assert!(r.unwrap_err().contains("Se detuvo"));
        assert_eq!(b.c.texts("select count(*) from t").await.unwrap()[0][0].as_deref(), Some("0"));
        let t = std::time::Instant::now();
        let r = sync(Side { db: a.db, c: a.c }, Side { db: b.db, c: b.c }, vec![], &whole(&s.tables), None, &|_| Ok(())).await.unwrap();
        println!("copiada en {:?}", t.elapsed());
        assert_eq!(r.rows, n);
        let t = std::time::Instant::now();
        assert_eq!(differ(&mut a, &mut b, "grande").await, 0);
        println!("comparada en {:?}", t.elapsed());
        drop((ca, cb));
        clean("pg", "big_a").await;
        clean("my", "big_b").await;
    }
}
