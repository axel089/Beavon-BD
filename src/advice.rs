//! Consejos sobre un plan: qué tabla se lee entera, qué índice falta, qué orden sobra y qué estimación falla.
//! Cada consejo dice en qué se basa. Nada de esto ejecuta cambios: el índice se propone y lo crea el usuario.
use crate::{
    db::{Conn, Engine, Res},
    ddl::{ident, lit, plan, qualified, Change},
    explain::{n, stopped, walk, Node, Step, NOT_FN},
    schema::{columns, indexes, TableRef},
    split::{tokens, Token},
};
use serde::Serialize;
use std::collections::HashMap;

/// Por debajo de estas filas, leer la tabla entera es lo normal.
const SMALL: f64 = 1000.0;
/// Si la condición deja pasar más de esta parte de la tabla, un índice apenas ayuda.
const FEW: f64 = 0.3;

#[derive(Clone, Debug, Serialize)]
pub struct NewIndex {
    pub table: TableRef,
    pub name: String,
    pub columns: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Advice {
    /// index, warn, info u ok.
    pub kind: &'static str,
    pub title: String,
    pub text: String,
    /// En qué se basa.
    pub why: String,
    pub sql: Option<String>,
    pub index: Option<NewIndex>,
}

pub struct Known {
    pub at: TableRef,
    /// (nombre, tipo)
    pub cols: Vec<(String, String)>,
    pub indexes: Vec<(String, Vec<String>)>,
    pub size: Option<f64>,
}

type Aliases = HashMap<String, Option<(String, String)>>;

/// Palabras que no pueden ser el alias de la tabla que las precede.
const STOP: [&str; 36] = [
    "WHERE", "GROUP", "HAVING", "ORDER", "UNION", "INTERSECT", "EXCEPT", "LIMIT", "OFFSET", "FETCH", "FOR", "ON", "USING", "JOIN", "INNER", "LEFT", "RIGHT", "FULL", "CROSS", "NATURAL", "STRAIGHT_JOIN", "SET", "VALUES", "SELECT", "WINDOW", "RETURNING",
    "FORCE", "USE", "IGNORE", "PARTITION", "TABLESAMPLE", "WITH", "WHEN", "INDEXED", "NOT", "OUTER",
];

/// Lee «a.b.c» desde `i`: (calificador, nombre) y la posición siguiente.
fn path(t: &[Token], mut i: usize) -> Option<(Option<String>, String, usize)> {
    let mut name = t.get(i)?.name()?;
    let mut qual = None;
    i += 1;
    while i + 1 < t.len() && t[i].is(".") {
        qual = Some(std::mem::replace(&mut name, t[i + 1].name().unwrap_or_default()));
        i += 2;
    }
    Some((qual, name, i))
}

/// Tabla (esquema, nombre) de cada alias, en minúsculas. Un alias repetido con otra tabla no se resuelve.
pub fn aliases(toks: &[Token]) -> Aliases {
    let mut out = Aliases::new();
    let (mut from, mut expect, mut i) = (vec![false], false, 0);
    while i < toks.len() {
        let t = &toks[i];
        i += 1;
        if t.any(&["FROM", "JOIN", "UPDATE", "INTO", "STRAIGHT_JOIN"]) {
            *from.last_mut().unwrap() = true;
            expect = true;
        } else if t.is("(") {
            from.push(false);
            expect = false;
        } else if t.is(")") {
            if from.len() > 1 {
                from.pop();
            }
        } else if t.is(",") {
            expect = *from.last().unwrap();
        } else if t.any(&["WHERE", "GROUP", "ORDER", "HAVING", "SET", "SELECT", "LIMIT", "UNION"]) {
            *from.last_mut().unwrap() = false;
            expect = false;
        } else if expect && !t.any(&["ONLY", "LATERAL"]) {
            expect = false;
            let Some((space, name, next)) = path(toks, i - 1) else { continue };
            i = next;
            if toks.get(i).is_some_and(|x| x.is("AS")) {
                i += 1;
            }
            let mut key = name.clone();
            if let Some(a) = toks.get(i).filter(|x| !x.any(&STOP)).and_then(|x| x.name()) {
                key = a;
                i += 1;
            }
            let v = Some((space.unwrap_or_default(), name));
            let same = out.entry(key.to_lowercase()).or_insert_with(|| v.clone());
            if *same != v {
                *same = None;
            }
        }
    }
    out
}

/// Columnas, índices y tamaño de las tablas que aparecen en el plan, por alias.
pub async fn lookup(c: &mut Conn, db: &str, root: &Node, known: &Aliases) -> Res<HashMap<String, Known>> {
    let e = c.engine();
    let mut want: Vec<(String, TableRef)> = vec![];
    walk(root, &mut |x| {
        if x.table.is_empty() || x.table.starts_with('<') || want.iter().any(|w| w.0 == x.table) || want.len() == 20 {
            return;
        }
        let (space, name) = match (&x.real, known.get(&x.table.to_lowercase())) {
            (Some(r), _) | (_, Some(Some(r))) => r.clone(),
            (_, Some(None)) => return,
            _ => (String::new(), x.table.clone()),
        };
        let at = match e {
            Engine::Mysql => TableRef { db: if space.is_empty() { db.into() } else { space }, schema: String::new(), name },
            Engine::Postgres => TableRef { db: db.into(), schema: space, name },
            Engine::Sqlite => TableRef { db: db.into(), schema: String::new(), name },
        };
        want.push((x.table.clone(), at));
    });
    let mut out = HashMap::new();
    for (alias, at) in want {
        stopped(c)?;
        // Vistas, tablas temporales o sin permiso: el plan se enseña igual, sin consejos sobre ellas
        let (Ok(cols), Ok(idx)) = (columns(c, &at).await, indexes(c, &at).await) else { continue };
        if cols.is_empty() {
            continue;
        }
        let size = match e {
            Engine::Postgres => c.texts(&format!("SELECT reltuples FROM pg_class WHERE oid = {}::regclass", lit(e, &qualified(e, &at)))).await.ok(),
            // Contar una tabla enorme tardaría; el mayor rowid es una buena aproximación
            Engine::Sqlite => c.texts(&format!("SELECT max(rowid) FROM {}", ident(e, &at.name))).await.ok(),
            Engine::Mysql => None,
        };
        let size = size.and_then(|r| r.first()?[0].as_ref()?.parse::<f64>().ok()).filter(|s| *s >= 0.0);
        out.insert(alias, Known { at, cols: cols.into_iter().map(|c| (c.name, c.ty)).collect(), indexes: idx.into_iter().map(|i| (i.name, i.columns)).collect(), size });
    }
    Ok(out)
}

#[derive(Debug, Default, PartialEq)]
struct Conds {
    eq: Vec<String>,
    range: Vec<String>,
    /// (función, columna)
    wrapped: Vec<(String, String)>,
    /// LIKE que empieza por comodín.
    wild: Vec<String>,
    or: bool,
}

/// Quita las conversiones «::tipo» con que PostgreSQL adorna sus condiciones.
fn uncast<'a>(toks: &[Token<'a>]) -> Vec<Token<'a>> {
    let mut out = vec![];
    let mut i = 0;
    while i < toks.len() {
        if !toks[i].is("::") {
            out.push(toks[i]);
            i += 1;
            continue;
        }
        i += 2;
        while toks.get(i).is_some_and(|t| t.any(&["VARYING", "PRECISION", "WITH", "WITHOUT", "TIME", "ZONE"])) {
            i += 1;
        }
        for (a, b) in [("(", ")"), ("[", "]")] {
            if toks.get(i).is_some_and(|t| t.is(a)) {
                while i < toks.len() && !toks[i].is(b) {
                    i += 1;
                }
                i += 1;
            }
        }
    }
    out
}

/// Cómo usa una condición las columnas de una tabla. `mine` devuelve el nombre real si la columna es suya;
/// `joins` acepta también las comparaciones con columnas de otras tablas.
fn conds(e: Engine, toks: &[Token], joins: bool, mine: &dyn Fn(Option<&str>, &str) -> Option<String>) -> Conds {
    const EQ: [&str; 2] = ["=", "<=>"];
    const RANGE: [&str; 4] = ["<", ">", "<=", ">="];
    let t = uncast(toks);
    let is = |i: Option<usize>, l: &[&str]| i.and_then(|i| t.get(i)).is_some_and(|x| x.any(l));
    // Otro lado de la comparación: un valor fijo, o una columna de otra tabla si se admiten
    let usable = |i: usize| {
        let Some((q, name, next)) = path(&t, i) else { return true };
        let fixed = is(Some(next), &["("]) || (q.is_none() && is(Some(i), &["NULL", "TRUE", "FALSE", "CURRENT_DATE", "CURRENT_TIMESTAMP"]));
        fixed || (joins && mine(q.as_deref(), &name).is_none())
    };
    let mut out = Conds::default();
    let mut open: Vec<Option<(String, usize)>> = vec![];
    let mut i = 0;
    while i < t.len() {
        if t[i].is("(") {
            open.push(i.checked_sub(1).filter(|&p| !t[p].any(&NOT_FN)).and_then(|p| t[p].name()).map(|f| (f, i)));
        } else if t[i].is(")") {
            open.pop();
        }
        out.or |= t[i].is("OR");
        let from = i;
        let Some((qual, name, next)) = path(&t, i) else {
            i += 1;
            continue;
        };
        i = next;
        let Some(col) = mine(qual.as_deref(), &name).filter(|_| !is(Some(next), &["("])) else { continue };
        if let Some((f, at)) = open.iter().flatten().next() {
            // Solo cuenta si lo que se compara es el resultado de la función
            let (mut depth, mut close) = (0, *at);
            while close < t.len() {
                depth += if t[close].is("(") { 1 } else if t[close].is(")") { -1 } else { 0 };
                if depth == 0 {
                    break;
                }
                close += 1;
            }
            let cmp = ["=", "<=>", "<", ">", "<=", ">=", "LIKE", "~~", "IN", "BETWEEN"];
            let sum = ["COUNT", "SUM", "MIN", "MAX", "AVG"].iter().any(|a| a.eq_ignore_ascii_case(f));
            if !sum && (is(Some(close + 1), &cmp) || is(at.checked_sub(2), &cmp)) && !out.wrapped.iter().any(|w| w.1 == col) {
                out.wrapped.push((f.to_uppercase(), col));
            }
            continue;
        }
        let mut l = from.checked_sub(1);
        while is(l, &["("]) {
            l = l.unwrap().checked_sub(1);
        }
        let mut r = next;
        while is(Some(r), &[")"]) {
            r += 1;
        }
        if is(l, &["+", "-", "*", "/", "%"]) {
            continue;
        }
        let mut other = r + 1;
        while is(Some(other), &["("]) {
            other += 1;
        }
        let list = if is(Some(r), &EQ) && usable(other) || is(Some(r), &["IN"]) || (is(Some(r), &["IS"]) && !is(Some(r + 1), &["NOT"])) {
            &mut out.eq
        } else if is(Some(r), &RANGE) && usable(other) || is(Some(r), &["BETWEEN"]) {
            &mut out.range
        } else if is(Some(r), &["LIKE", "~~", "ILIKE", "~~*"]) {
            if t.get(other).map_or("", |x| x.s).trim_start_matches(['\'', '"']).starts_with(['%', '_']) {
                &mut out.wild
            } else if e == Engine::Mysql {
                &mut out.range
            } else {
                continue; // en los otros motores un índice normal no sirve para LIKE
            }
        } else if let Some(p) = l.filter(|&p| p > 0 && (is(Some(p), &EQ) || is(Some(p), &RANGE))) {
            // «c.id = p.cliente_id»: el otro lado termina justo antes del operador
            let mut q = p - 1;
            while q > 0 && t[q].is(")") {
                q -= 1;
            }
            if !usable(if q >= 2 && t[q - 1].is(".") { q - 2 } else { q }) {
                continue;
            }
            if is(Some(p), &EQ) { &mut out.eq } else { &mut out.range }
        } else {
            continue;
        };
        if !list.contains(&col) {
            list.push(col);
        }
    }
    let eq = out.eq.clone();
    out.range.retain(|c| !eq.contains(c));
    out
}

/// ORDER BY principal.
#[derive(Default)]
struct Order {
    there: bool,
    limit: bool,
    /// (calificador, columna) de cada clave, si todas son columnas sueltas en el mismo sentido.
    keys: Option<Vec<(Option<String>, String)>>,
}

fn order_by(toks: &[Token]) -> Order {
    let mut out = Order::default();
    let (mut depth, mut at, mut union) = (0, 0, false);
    for (i, t) in toks.iter().enumerate() {
        depth += if t.is("(") { 1 } else if t.is(")") { -1 } else { 0 };
        if depth == 0 {
            if t.is("ORDER") {
                out.there = true;
                at = i + 2;
            }
            out.limit |= t.any(&["LIMIT", "FETCH"]);
            union |= t.any(&["UNION", "INTERSECT", "EXCEPT"]);
        }
    }
    if !out.there || union {
        return out;
    }
    let (mut keys, mut desc) = (vec![], vec![]);
    loop {
        let Some((qual, name, next)) = path(toks, at) else { return out };
        keys.push((qual, name));
        at = next;
        let down = toks.get(at).is_some_and(|t| t.is("DESC"));
        desc.push(down);
        if down || toks.get(at).is_some_and(|t| t.is("ASC")) {
            at += 1;
        }
        match toks.get(at) {
            Some(t) if t.is(",") => at += 1,
            Some(t) if !t.any(&["LIMIT", "OFFSET", "FETCH", "FOR"]) => return out,
            _ => break,
        }
    }
    if desc.iter().all(|d| *d == desc[0]) {
        out.keys = Some(keys);
    }
    out
}

pub struct Ctx<'a> {
    pub e: Engine,
    pub toks: &'a [Token<'a>],
    pub tables: &'a HashMap<String, Known>,
    pub measured: bool,
    pub maria: bool,
    /// MySQL 8 o posterior.
    pub new: bool,
}

impl Ctx<'_> {
    /// Nombre real de la columna si pertenece sin duda a la tabla de ese alias.
    fn col(&self, alias: &str, qual: Option<&str>, name: &str) -> Option<String> {
        let has = |t: &Known| t.cols.iter().find(|c| c.0.eq_ignore_ascii_case(name)).map(|c| c.0.clone());
        let hit = has(self.tables.get(alias)?)?;
        let ok = match qual {
            Some(q) => q.eq_ignore_ascii_case(alias),
            None => !self.tables.iter().any(|(a, o)| a != alias && has(o).is_some()),
        };
        ok.then_some(hit)
    }

    /// Los tipos largos no admiten un índice normal.
    fn indexable(&self, alias: &str, col: &str) -> bool {
        let ty = self.tables[alias].cols.iter().find(|c| c.0 == col).map(|c| c.1.to_lowercase()).unwrap_or_default();
        let bad: &[&str] = match self.e {
            Engine::Mysql => &["text", "blob", "json", "geometry", "point", "polygon"],
            Engine::Postgres => &["json", "xml", "point", "polygon", "box", "path", "circle", "line", "tsvector"],
            Engine::Sqlite => &[],
        };
        !bad.iter().any(|b| ty.contains(b))
    }

    fn index(&self, alias: &str, cols: &[String]) -> (Option<String>, Option<NewIndex>) {
        let t = &self.tables[alias];
        let clean: String = format!("idx_{}_{}", t.at.name, cols.join("_")).chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).take(40).collect();
        let mut name = clean.clone();
        let mut k = 2;
        while t.indexes.iter().any(|i| i.0.eq_ignore_ascii_case(&name)) {
            name = format!("{clean}_{k}");
            k += 1;
        }
        let sql = plan(self.e, &Change::AddIndex { table: t.at.clone(), name: name.clone(), columns: cols.to_vec(), unique: false }).unwrap_or_default();
        (Some(sql.join(";\n") + ";"), Some(NewIndex { table: t.at.clone(), name, columns: cols.to_vec() }))
    }
}

fn names(cols: &[String]) -> String {
    match cols {
        [] => String::new(),
        [a] => a.clone(),
        [a @ .., z] => format!("{} y {z}", a.join(", ")),
    }
}

type Found<'a> = Vec<(&'a Node, Option<(&'a str, f64)>)>;

/// Lecturas completas, con la condición de la unión que las rodea y las filas del otro lado.
fn scans<'a>(x: &'a Node, join: Option<(&'a str, f64)>, out: &mut Found<'a>) {
    if x.step == Step::Scan {
        out.push((x, join));
    }
    for (i, k) in x.children.iter().enumerate() {
        let j = match (x.step, x.children.len()) {
            (Step::Join, 2) if !x.cond.is_empty() => Some((x.cond.as_str(), x.children[1 - i].rows.unwrap_or(f64::MAX))),
            (Step::Join, _) => None,
            (_, 1) => join,
            _ => None,
        };
        scans(k, j, out);
    }
}

pub fn advise(cx: &Ctx, shape: &Node, root: &Node) -> Vec<Advice> {
    let lite = cx.e == Engine::Sqlite;
    let guess = if cx.measured { "medido" } else { "estimado" };
    let order = order_by(cx.toks);
    let mut sort = None;
    walk(shape, &mut |x| sort = sort.or((x.step == Step::Sort).then_some(x)));
    // Claves del ORDER BY si todas son columnas de esa tabla que admiten índice
    let sort_cols = |alias: &str| -> Option<Vec<String>> { order.keys.as_ref()?.iter().map(|(q, n)| cx.col(alias, q.as_deref(), n).filter(|c| cx.indexable(alias, c))).collect() };
    let mut sort_done = false;
    let mut out: Vec<Advice> = vec![];
    let mut list = vec![];
    scans(shape, None, &mut list);
    let mut seen: Vec<&str> = vec![];

    for &(x, join) in &list {
        if seen.contains(&x.table.as_str()) {
            continue;
        }
        seen.push(&x.table);
        let Some(t) = cx.tables.get(&x.table) else { continue };
        let Some(size) = x.size.or(t.size).filter(|s| *s >= SMALL) else { continue };
        let name = &t.at.name;
        let mine = |q: Option<&str>, n: &str| cx.col(&x.table, q, n);
        let cond: Vec<Token> = if lite {
            // SQLite no dice con qué filtra: se mira el WHERE de la consulta
            let mut on = false;
            let mut keep = |k: &&Token| {
                if k.any(&["WHERE", "ON"]) {
                    on = true
                } else if k.any(&["SELECT", "FROM", "JOIN", "GROUP", "ORDER", "HAVING", "LIMIT", "UNION", "SET"]) {
                    on = false
                }
                on
            };
            cx.toks.iter().filter(|k| keep(k)).copied().collect()
        } else {
            tokens(cx.e, &x.cond)
        };
        // En SQLite, la condición de la unión solo ayuda a la tabla que se lee por dentro
        let inner = !lite || shape.children.first().is_some_and(|f| f.table != x.table);
        let mut k = conds(cx.e, &cond, inner, &mine);
        let kept = x.kept.or(x.rows.map(|r| r / size)).filter(|_| !lite).map(|p| p.clamp(0.0, 1.0));
        // Sin estadísticas de la columna, MariaDB dice que pasan todas: en realidad no lo sabe
        let blind = !cx.measured && !x.cond.is_empty() && kept == Some(1.0);
        let kept = kept.filter(|_| !blind);
        let mut few = kept.map_or(true, |p| p <= FEW);
        let mut why = match kept {
            Some(p) if !x.cond.is_empty() => format!("El plan lee {} filas de {name} y se queda con {} ({guess}).", n(size), n(size * p)),
            _ if blind => format!("El plan lee las {} filas de {name}, y el servidor no sabe cuántas cumplen la condición. Mide de verdad para comprobarlo.", n(size)),
            _ => format!("El plan lee las {} filas de {name} (aproximadas).", n(size)),
        };
        // Sin filtro propio, un índice solo sirve si la unión busca pocas filas de una tabla grande
        if let (true, Some((c, other))) = (x.cond.is_empty() && size >= 10_000.0, join) {
            if other <= size * 0.02 {
                k = conds(cx.e, &tokens(cx.e, c), true, &mine);
                few = true;
                why = format!("Se leen las {} filas de {name} para unirlas con solo {} ({guess}).", n(size), n(other));
            }
        }
        let mut push = |kind, text: String, (sql, index)| out.push(Advice { kind, title: format!("Se lee entera la tabla {name}"), text, why: why.clone(), sql, index });
        const NONE: (Option<String>, Option<NewIndex>) = (None, None);
        for (f, c) in &k.wrapped {
            push("warn", format!("La condición aplica {f}() a {c}, y así no se puede usar un índice normal de esa columna. Compara la columna sola: por ejemplo, un rango de fechas en vez de YEAR(fecha)."), NONE);
        }
        for c in &k.wild {
            push("warn", format!("El LIKE de {c} empieza por un comodín y obliga a mirar todas las filas. Si puedes, busca por el principio del texto o usa un índice de texto completo."), NONE);
        }
        let mut cols = k.eq.clone();
        cols.extend(k.range.first().cloned());
        if cols.is_empty() {
            if cond.is_empty() && !order.limit && list.len() == 1 {
                push("info", "La consulta no filtra esta tabla, así que tiene que leerla entera. Si no necesitas todas las filas, añade un WHERE o un LIMIT.".into(), NONE);
            }
            continue;
        }
        if k.or && cols.len() > 1 {
            push("warn", format!("Las condiciones sobre {} van unidas con OR, y un solo índice no las cubre. Prueba a separar la consulta en dos con UNION.", names(&cols)), NONE);
            continue;
        }
        if !few {
            push("info", format!("La condición deja pasar el {:.0} % de la tabla. Con tantas filas, un índice en {} ayudaría poco.", kept.unwrap_or(1.0) * 100.0, names(&cols)), NONE);
            continue;
        }
        if let Some(c) = cols.iter().find(|c| !cx.indexable(&x.table, c)) {
            push("warn", format!("La condición usa {c}, cuyo tipo no admite un índice normal."), NONE);
            continue;
        }
        // Si solo hay igualdades, el índice puede dar además las filas ya ordenadas
        let mut plus = String::new();
        if let (true, Some(s)) = (k.range.is_empty() && !k.or && order.limit && sort.is_some(), sort_cols(&x.table)) {
            let extra: Vec<_> = s.into_iter().filter(|c| !cols.contains(c)).collect();
            if !extra.is_empty() {
                plus = format!(" y las da ya ordenadas por {}", names(&extra));
                cols.extend(extra);
                sort_done = true;
            }
        }
        if let Some(i) = t.indexes.iter().find(|i| i.1.len() >= cols.len() && i.1.iter().zip(&cols).all(|(a, b)| a.eq_ignore_ascii_case(b))) {
            push("info", format!("El índice {} ya cubre {}, pero el motor calculó que leer toda la tabla sale más barato. Suele pasar cuando la condición deja muchas filas o los tipos comparados no coinciden.", i.0, names(&cols)), NONE);
            continue;
        }
        push("index", format!("Falta un índice en {}. Con él, el motor va directo a las filas que cumplen la condición{plus}. Cada índice ocupa espacio y hace algo más lentas las escrituras.", names(&cols)), cx.index(&x.table, &cols));
    }

    // SQLite construye en cada ejecución el índice que echa en falta
    walk(shape, &mut |x| {
        let Some((_, cols)) = x.raw.rsplit_once('(').filter(|_| lite && x.raw.contains("AUTOMATIC")) else { return };
        let cols: Vec<String> = cols.trim_end_matches(')').split(" AND ").filter_map(|p| cx.col(&x.table, Some(&x.table), p.trim_end_matches(['=', '?', '<', '>', ' ']))).collect();
        if cols.is_empty() {
            return;
        }
        let (sql, index) = cx.index(&x.table, &cols);
        out.push(Advice { kind: "index", title: format!("Falta un índice en {}", cx.tables[&x.table].at.name), text: format!("SQLite crea un índice temporal sobre {} cada vez que se ejecuta la consulta. Si lo guardas, se ahorra ese trabajo.", names(&cols)), why: format!("El plan dice: {}.", x.raw), sql, index });
    });

    if let (Some(s), true, false) = (sort, order.there, sort_done) {
        let below = s.children.iter().filter_map(|k| k.actual.or(k.rows)).fold(0.0, f64::max);
        let big = if lite { cx.tables.values().filter_map(|t| t.size).fold(0.0, f64::max) } else { below };
        let disk = s.info.iter().any(|i| i.contains("en disco"));
        let why = format!("El plan ordena {} {} filas{} antes de responder.", if lite { "hasta" } else { "unas" }, n(big), if disk { ", y no le cupieron en memoria," } else { "" });
        let title = "Se ordena sin ayuda de un índice".to_string();
        // Una sola tabla, sin filtros ni grupos: un índice puede evitar todo el trabajo
        let whole = match list[..] {
            [(x, _)] if order.limit && cx.tables.len() == 1 && !cx.toks.iter().any(|t| t.any(&["WHERE", "GROUP", "DISTINCT"])) => sort_cols(&x.table).map(|c| (x, c)),
            _ => None,
        };
        if let Some((x, cols)) = whole.filter(|_| big >= SMALL) {
            let (sql, index) = cx.index(&x.table, &cols);
            out.push(Advice { kind: "index", title, text: format!("Con un índice en {}, el motor toma las primeras filas ya ordenadas y para, sin leer ni ordenar el resto.", names(&cols)), why, sql, index });
        } else if disk || big >= 10_000.0 {
            let text = if order.limit { "Reduce antes las filas con un WHERE más concreto: ordenar cuesta más cuantas más llegan." } else { "Si solo necesitas las primeras, añade LIMIT; si no, filtra más antes de ordenar." };
            out.push(Advice { kind: "warn", title, text: text.into(), why, sql: None, index: None });
        }
    }

    if cx.measured {
        let mut off = vec![];
        misjudged(root, false, &mut off);
        for (x, alias) in off.into_iter().take(3) {
            let Some(t) = cx.tables.get(alias) else { continue };
            let q = if lite { ident(cx.e, &t.at.name) } else { qualified(cx.e, &t.at) };
            // En MySQL, sin índice, solo un histograma mejora la estimación de una columna
            let cond = tokens(cx.e, cond_of(shape, alias));
            let k = conds(cx.e, &cond, false, &|q, n| cx.col(alias, q, n));
            let cols: Vec<_> = [k.eq, k.range].concat().iter().map(|c| ident(cx.e, c)).collect();
            let sql = match cx.e {
                Engine::Mysql if cx.maria => format!("ANALYZE TABLE {q} PERSISTENT FOR ALL;"),
                Engine::Mysql if cx.new && !cols.is_empty() => format!("ANALYZE TABLE {q} UPDATE HISTOGRAM ON {} WITH 100 BUCKETS;", cols.join(", ")),
                Engine::Mysql => format!("ANALYZE TABLE {q};"),
                _ => format!("ANALYZE {q};"),
            };
            out.push(Advice {
                kind: "warn",
                title: format!("El motor calculó mal las filas de {}", t.at.name),
                text: "Con una estimación tan alejada puede elegir un camino peor. Actualizar las estadísticas de la tabla suele arreglarlo, y no cambia tus datos.".into(),
                why: format!("Esperaba {} filas y salieron {}.", n(x.rows.unwrap_or(0.0)), n(x.actual.unwrap_or(0.0))),
                sql: Some(sql),
                index: None,
            });
        }
    }
    if out.is_empty() {
        out.push(Advice { kind: "ok", title: "No hay nada claro que mejorar".into(), text: "El plan no lee enteras tablas grandes sin motivo ni ordena demasiadas filas.".into(), why: format!("Se revisaron las lecturas completas, los órdenes{} del plan {guess}.", if cx.measured && !lite { " y las estimaciones" } else { "" }), sql: None, index: None });
    }
    out
}

/// Pasos sobre una tabla cuya estimación falla por diez veces o más.
fn misjudged<'a>(x: &'a Node, cut: bool, off: &mut Vec<(&'a Node, &'a str)>) {
    // Bajo un LIMIT es normal leer menos de lo previsto
    let cut = cut || x.step == Step::Limit;
    let alias = if x.title == "Filtrar" && x.children.len() == 1 { &x.children[0].table } else { &x.table };
    if let (Some(e), Some(a), false) = (x.rows, x.actual, alias.is_empty()) {
        let (hi, lo) = (e.max(a), e.min(a).max(1.0));
        if hi >= 100.0 && hi / lo >= 10.0 && !(cut && a < e) && !off.iter().any(|o| o.1 == alias) {
            off.push((x, alias));
        }
    }
    x.children.iter().for_each(|k| misjudged(k, cut, off));
}

fn cond_of<'a>(x: &'a Node, alias: &str) -> &'a str {
    if x.table == alias && !x.cond.is_empty() {
        return &x.cond;
    }
    x.children.iter().map(|k| cond_of(k, alias)).find(|c| !c.is_empty()).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_conditions() {
        let mine = |q: Option<&str>, n: &str| (q.map_or(true, |q| q == "p") && ["estado", "alta", "cliente_id", "cantidad"].contains(&n)).then(|| n.to_string());
        let c = |e, s: &str| conds(e, &tokens(e, s), true, &mine);
        let k = c(Engine::Postgres, "(((p.estado)::text = 'x'::character varying(9)) AND (p.alta >= '2026-01-01'::date))");
        assert_eq!((k.eq, k.range), (vec!["estado".into()], vec!["alta".to_string()]));
        assert_eq!(c(Engine::Mysql, "(`t`.`c`.`id` = `t`.`p`.`cliente_id`)").eq, ["cliente_id"]);
        assert_eq!(c(Engine::Postgres, "(c.id = p.cliente_id)").eq, ["cliente_id"]);
        assert_eq!(c(Engine::Mysql, "year(p.alta) = 2026 and 5 < p.cantidad").wrapped, [("YEAR".to_string(), "alta".to_string())]);
        assert_eq!(c(Engine::Mysql, "5 < p.cantidad").range, ["cantidad"]);
        assert_eq!(c(Engine::Mysql, "p.estado like '%x' or p.cantidad + 1 = 3"), Conds { wild: vec!["estado".into()], or: true, ..Default::default() });
        assert_eq!(c(Engine::Mysql, "p.estado <> 'a' and p.estado is not null and p.cantidad = p.cliente_id"), Conds::default());
    }

    #[test]
    fn finds_aliases_and_order() {
        let e = Engine::Mysql;
        let t = tokens(e, "select * from clientes c join otra.pedidos as p on p.x=c.x, z where a in (select id from clientes) order by c.nombre desc, p.id desc limit 3");
        let a = aliases(&t);
        assert_eq!(a["c"], Some(("".into(), "clientes".into())));
        assert_eq!(a["p"], Some(("otra".into(), "pedidos".into())));
        assert!(a.contains_key("z") && a.contains_key("clientes"));
        let o = order_by(&t);
        assert!(o.limit && o.keys.unwrap().len() == 2);
        assert!(order_by(&tokens(e, "select 1 from t order by a desc, b")).keys.is_none());
        assert!(aliases(&tokens(e, "select 1 from a x union select 1 from b x"))["x"].is_none());
    }
}
