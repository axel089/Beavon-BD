//! Cambios que ALTER TABLE de SQLite no admite: se edita el CREATE TABLE original y se reconstruye la tabla.
use crate::{
    db::{Conn, Engine, Res},
    ddl::{fk_rule, ident, Change},
    schema::{self, Column, TableRef},
};

const E: Engine = Engine::Sqlite;

#[derive(Clone, Debug)]
struct Tok {
    a: usize,
    b: usize,
    /// Palabra sin comillas en mayúsculas, o vacía.
    kw: String,
    depth: i32,
}

fn tokens(s: &str) -> Vec<Tok> {
    let b = s.as_bytes();
    let (mut i, mut depth, mut out) = (0, 0, vec![]);
    while i < b.len() {
        let a = i;
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"--") {
            i = s[i..].find('\n').map_or(b.len(), |p| i + p);
            continue;
        }
        if b[i..].starts_with(b"/*") {
            i = s[i + 2..].find("*/").map_or(b.len(), |p| i + p + 4);
            continue;
        }
        let mut kw = String::new();
        if matches!(c, b'\'' | b'"' | b'`' | b'[') {
            let end = if c == b'[' { b']' } else { c };
            i += 1;
            while i < b.len() {
                if b[i] == end {
                    i += 1;
                    if end == b']' || b.get(i) != Some(&end) {
                        break;
                    }
                }
                i += 1;
            }
        } else if c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'$' | b'.') || b[i] >= 0x80) {
                i += 1;
            }
            kw = s[a..i].to_ascii_uppercase();
        } else {
            i += 1;
        }
        if c == b')' {
            depth -= 1;
        }
        out.push(Tok { a, b: i.min(b.len()), kw, depth });
        if c == b'(' {
            depth += 1;
        }
    }
    out
}

fn unquote(s: &str) -> String {
    let c = s.chars().next().unwrap_or(' ');
    if s.len() < 2 || !matches!(c, '"' | '`' | '[' | '\'') {
        return s.into();
    }
    let q = if c == '[' { ']' } else { c };
    s[1..s.len() - 1].replace(&format!("{q}{q}"), &q.to_string())
}

/// La palabra aparece como tal, no dentro de un comentario, un texto o un nombre entre comillas.
pub fn has_word(sql: &str, kw: &str) -> bool {
    tokens(sql).iter().any(|t| t.kw == kw)
}

/// Cuerpo de un CREATE TABLE partido en definiciones.
struct Body {
    head: String,
    segs: Vec<String>,
    tail: String,
}

fn parse(sql: &str) -> Res<Body> {
    let t = tokens(sql);
    if t.iter().take(3).any(|x| x.kw == "VIRTUAL") {
        return Err("Las tablas virtuales de SQLite no se pueden modificar.".into());
    }
    let open = t.iter().position(|x| &sql[x.a..x.b] == "(" && x.depth == 0).ok_or("No se entiende la definición de la tabla.")?;
    let close = t.iter().skip(open + 1).position(|x| &sql[x.a..x.b] == ")" && x.depth == 0).ok_or("No se entiende la definición de la tabla.")? + open + 1;
    let segs = t[open + 1..close].split(|x| x.depth == 1 && &sql[x.a..x.b] == ",").filter(|g| !g.is_empty()).map(|g| sql[g[0].a..g[g.len() - 1].b].to_string()).collect();
    Ok(Body { head: sql[..t[open].a].trim().to_string(), segs, tail: sql[t[close].b..].trim().to_string() })
}

/// Definición de un índice o una restricción: lo de antes del paréntesis, cada columna y lo de después.
pub fn split(sql: &str) -> Res<(String, Vec<String>, String)> {
    parse(sql).map(|b| (b.head, b.segs, b.tail))
}

/// Lo que sigue a `REFERENCES tabla (columnas)` en una clave foránea, con un espacio delante.
pub fn after_ref(def: &str) -> String {
    let t = tokens(def);
    let Some(r) = t.iter().position(|x| x.kw == "REFERENCES" && x.depth == 0) else { return String::new() };
    let end = match t[r..].iter().position(|x| &def[x.a..x.b] == "(") {
        Some(_) => t[r..].iter().position(|x| &def[x.a..x.b] == ")").map(|p| r + p),
        None => Some(r + 1), // SQLite permite no decir las columnas
    };
    let rest = end.and_then(|i| t.get(i)).map_or("", |x| def[x.b..].trim());
    if rest.is_empty() { String::new() } else { format!(" {rest}") }
}

/// Cambia la regla ON DELETE y deja como está todo lo demás: MATCH, ON UPDATE, DEFERRABLE, NOT VALID…
pub fn swap_delete(def: &str, rule: &str) -> String {
    let t = tokens(def);
    let kw = |i: usize| t.get(i).filter(|x| x.depth == 0).map_or("", |x| x.kw.as_str());
    let join = |a: &str, b: &str| {
        let add = if rule == "NO ACTION" { String::new() } else { format!(" ON DELETE {rule}") };
        format!("{}{add}{}{}", a.trim_end(), if b.trim().is_empty() { "" } else { " " }, b.trim())
    };
    if let Some(i) = (0..t.len()).find(|&i| kw(i) == "ON" && kw(i + 1) == "DELETE") {
        let n = if ["NO", "SET"].contains(&kw(i + 2)) { 2 } else { 1 };
        if (2..2 + n).map(|k| kw(i + k)).collect::<Vec<_>>().join(" ") == rule {
            return def.into();
        }
        let mut end = i + 1 + n;
        // PostgreSQL: SET NULL (columnas)
        if t.get(end + 1).is_some_and(|x| &def[x.a..x.b] == "(") {
            end = t.iter().skip(end + 1).position(|x| &def[x.a..x.b] == ")").map_or(end, |p| end + 1 + p);
        }
        return join(&def[..t[i].a], t.get(end).map_or("", |x| &def[x.b..]));
    }
    let at = (0..t.len()).find(|&i| ["NOT", "DEFERRABLE", "INITIALLY", "ENFORCED"].contains(&kw(i))).map_or(def.len(), |i| t[i].a);
    join(&def[..at], &def[at..])
}

const TABLE_KW: [&str; 5] = ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"];

fn column_name(seg: &str) -> Option<String> {
    let t = tokens(seg);
    let f = t.first()?;
    if TABLE_KW.contains(&f.kw.as_str()) {
        return None;
    }
    Some(unquote(&seg[f.a..f.b]))
}

/// Tipo y cláusulas de una columna: `nombre tipo cláusula*`.
fn clauses(seg: &str) -> (String, Vec<String>) {
    let t = tokens(seg);
    let kw = |i: usize| t.get(i).map_or("", |x| x.kw.as_str());
    let mut cuts = vec![];
    for i in 1..t.len() {
        if t[i].depth != 0 || (i >= 2 && kw(i - 2) == "CONSTRAINT") {
            continue;
        }
        let p = kw(i - 1);
        let cut = match kw(i) {
            "CONSTRAINT" | "PRIMARY" | "UNIQUE" | "CHECK" | "COLLATE" | "REFERENCES" | "GENERATED" => true,
            "NOT" => kw(i + 1) == "NULL",
            "NULL" => !["NOT", "DEFAULT", "SET"].contains(&p),
            "DEFAULT" => p != "SET",
            "AS" => p != "ALWAYS",
            _ => false,
        };
        if cut {
            cuts.push(i);
        }
    }
    let text = |a: usize, b: usize| if a < b { seg[t[a].a..t[b - 1].b].to_string() } else { String::new() };
    let first = cuts.first().copied().unwrap_or(t.len());
    let list = cuts.iter().enumerate().map(|(n, &i)| text(i, cuts.get(n + 1).copied().unwrap_or(t.len()))).collect();
    (text(1, first), list)
}

/// Palabra que identifica una cláusula o restricción, saltando `CONSTRAINT nombre`.
fn kind(clause: &str) -> String {
    let t = tokens(clause);
    let i = if t.first().is_some_and(|x| x.kw == "CONSTRAINT") { 2 } else { 0 };
    t.get(i).map(|x| x.kw.clone()).unwrap_or_default()
}

fn join(name: &str, ty: &str, cl: &[String]) -> String {
    [vec![name.to_string(), ty.to_string()], cl.to_vec()].concat().into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ")
}

fn list(c: &[String]) -> String {
    c.iter().map(|x| ident(E, x)).collect::<Vec<_>>().join(", ")
}

/// Quita del cuerpo lo que cumpla `gone`, tanto en la tabla como dentro de una columna.
fn strip(b: &mut Body, mut gone: impl FnMut(Option<&str>, &str) -> bool) {
    b.segs.retain(|s| column_name(s).is_some() || !gone(None, s));
    for s in &mut b.segs {
        if let Some(n) = column_name(s) {
            let (ty, cl) = clauses(s);
            let keep: Vec<_> = cl.iter().filter(|c| !gone(Some(&n), c)).cloned().collect();
            if keep.len() < cl.len() {
                *s = join(&ident(E, &n), &ty, &keep);
            }
        }
    }
}

/// Es la clave foránea de esas columnas, escrita en la tabla o dentro de una columna.
fn is_fk(columns: &[String], col: Option<&str>, c: &str) -> bool {
    match col {
        Some(n) => columns.len() == 1 && n.eq_ignore_ascii_case(&columns[0]) && kind(c) == "REFERENCES",
        None => {
            let t = tokens(c);
            let own: Vec<_> = t.iter().skip_while(|x| x.kw != "FOREIGN").take_while(|x| x.kw != "REFERENCES").filter(|x| x.depth == 1).map(|x| unquote(&c[x.a..x.b])).filter(|x| x != ",").collect();
            kind(c) == "FOREIGN" && own.len() == columns.len() && own.iter().zip(columns).all(|(a, b)| a.eq_ignore_ascii_case(b))
        }
    }
}

fn edit(sql: &str, ch: &Change) -> Res<Body> {
    let mut b = parse(sql)?;
    match ch {
        Change::SetPk { columns, .. } => {
            strip(&mut b, |_, c| kind(c) == "PRIMARY");
            if !columns.is_empty() {
                b.segs.push(format!("PRIMARY KEY ({})", list(columns)));
            }
        }
        Change::AddFk { name, columns, ref_table, ref_columns, on_delete, .. } => {
            let rule = fk_rule(columns, ref_columns, on_delete)?;
            b.segs.push(format!("CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON DELETE {rule}", ident(E, name), list(columns), ident(E, ref_table), list(ref_columns)));
        }
        Change::DropFk { columns, .. } => strip(&mut b, |col, c| is_fk(columns, col, c)),
        Change::EditFk { old, columns, ref_table, ref_columns, on_delete, .. } => {
            let rule = fk_rule(columns, ref_columns, on_delete)?;
            let mut was = vec![];
            strip(&mut b, |col, c| {
                let hit = is_fk(&old.columns, col, c);
                if hit {
                    was.push(c.to_string());
                }
                hit
            });
            let [def] = was.as_slice() else {
                return Err(if was.is_empty() { "Esa clave foránea ya no existe." } else { "Hay varias claves foráneas sobre las mismas columnas: quita la que sobre antes de editarla." }.into());
            };
            let t = tokens(def);
            let name = if t[0].kw == "CONSTRAINT" { format!("{} ", &def[..t[1].b]) } else { String::new() };
            b.segs.push(format!("{name}FOREIGN KEY ({}) REFERENCES {} ({}){}", list(columns), ident(E, ref_table), list(ref_columns), swap_delete(&after_ref(def), rule)));
        }
        Change::ChangeColumn { old, new, .. } => {
            let s = b.segs.iter_mut().find(|s| column_name(s).is_some_and(|n| n.eq_ignore_ascii_case(&old.name))).ok_or("La columna ya no existe.")?;
            let (_, mut cl) = clauses(s);
            cl.retain(|c| !matches!(kind(c).as_str(), "NOT" | "NULL" | "DEFAULT"));
            if !new.nullable {
                cl.insert(0, "NOT NULL".into());
            }
            if let Some(d) = new.default.as_ref().filter(|d| !d.trim().is_empty()) {
                cl.push(format!("DEFAULT {}", d.trim()));
            }
            *s = join(&ident(E, &old.name), new.ty.trim(), &cl);
        }
        Change::AddColumn { column, .. } => {
            let at = b.segs.iter().position(|s| column_name(s).is_none()).unwrap_or(b.segs.len());
            b.segs.insert(at, crate::ddl::definition(E, column, false)?);
        }
        Change::DropColumn { name, .. } => {
            let uses = |s: &str| tokens(s).iter().any(|t| unquote(&s[t.a..t.b]).eq_ignore_ascii_case(name));
            b.segs.retain(|s| match column_name(s) {
                Some(n) => !n.eq_ignore_ascii_case(name),
                None => !(["UNIQUE", "CHECK"].contains(&kind(s).as_str()) && uses(s)),
            });
        }
        _ => return Err("SQLite no permite este cambio.".into()),
    }
    Ok(b)
}

/// CREATE TABLE con varios cambios. Conserva lo que no se menciona: restricciones, COLLATE y opciones.
/// `uniques`: columnas de las restricciones UNIQUE que se quitan. `off` y `add`: definiciones de tabla que se quitan y se añaden.
pub fn amend(create: &str, changes: &[Change], uniques: &[Vec<String>], off: &[String], add: &[String]) -> Res<String> {
    let sql = |b: &Body| format!("CREATE TABLE t (\n  {}\n){}{}", b.segs.join(",\n  "), if b.tail.is_empty() { "" } else { " " }, b.tail);
    let mut now = create.to_string();
    for c in changes {
        now = sql(&edit(&now, c)?);
    }
    let mut b = parse(&now)?;
    strip(&mut b, |col, c| {
        kind(c) == "UNIQUE"
            && uniques.iter().any(|u| match col {
                Some(n) => u.len() == 1 && u[0].eq_ignore_ascii_case(n),
                None => {
                    let own: Vec<_> = tokens(c).iter().filter(|t| t.depth == 1).map(|t| unquote(&c[t.a..t.b])).filter(|x| x != ",").collect();
                    own.len() == u.len() && own.iter().zip(u).all(|(x, y)| x.eq_ignore_ascii_case(y))
                }
            })
    });
    b.segs.retain(|s| !off.contains(s));
    b.segs.extend(add.iter().cloned());
    Ok(sql(&b))
}

/// Valor para una columna obligatoria nueva sin valor por defecto.
fn zero(ty: &str) -> &'static str {
    let t = ty.to_ascii_uppercase();
    if ["INT", "REAL", "FLOA", "DOUB", "NUM", "DEC", "BOOL"].iter().any(|k| t.contains(k)) { "0" } else { "''" }
}

/// La misma definición con otro nombre de tabla.
pub fn renamed(create: &str, to: &str) -> Res<String> {
    let b = parse(create)?;
    Ok(format!("CREATE TABLE {} (\n  {}\n){}", ident(E, to), b.segs.join(",\n  "), if b.tail.is_empty() { String::new() } else { format!(" {}", b.tail) }))
}

/// Sentencias que sustituyen `t` por la definición `create`, copiando las columnas comunes.
pub fn rebuild(t: &str, create: &str, now: &[Column], want: &[Column], after: &[String]) -> Res<Vec<String>> {
    rebuild_body(t, &parse(create)?, now, want, after)
}

fn rebuild_body(t: &str, b: &Body, now: &[Column], want: &[Column], after: &[String]) -> Res<Vec<String>> {
    let tmp = ident(E, &format!("_castorsin_{t}"));
    let (mut to, mut from) = (vec![], vec![]);
    for w in want.iter().filter(|w| !w.generated) {
        let has = now.iter().any(|n| n.name.eq_ignore_ascii_case(&w.name));
        let name = ident(E, &w.name);
        // Un campo que pasa a obligatorio rellena sus NULL con el valor por defecto o con un valor vacío
        let fill = w.default.clone().unwrap_or_else(|| zero(&w.ty).into());
        let need = !w.nullable && !w.pk;
        if has {
            from.push(if need { format!("COALESCE({name}, {fill})") } else { name.clone() });
        } else if need && w.default.is_none() {
            from.push(fill);
        } else {
            continue;
        }
        to.push(name);
    }
    let mut out = vec![format!("CREATE TABLE {tmp} (\n  {}\n){}", b.segs.join(",\n  "), if b.tail.is_empty() { String::new() } else { format!(" {}", b.tail) })];
    if !to.is_empty() {
        out.push(format!("INSERT INTO {tmp} ({}) SELECT {} FROM {}", to.join(", "), from.join(", "), ident(E, t)));
    }
    out.push(format!("DROP TABLE {}", ident(E, t)));
    out.push(format!("ALTER TABLE {tmp} RENAME TO {}", ident(E, t)));
    out.extend(after.iter().cloned());
    Ok(out)
}

pub const BEFORE: [&str; 3] = ["PRAGMA foreign_keys = OFF", "PRAGMA legacy_alter_table = ON", "BEGIN"];
pub const AFTER: [&str; 3] = ["COMMIT", "PRAGMA legacy_alter_table = OFF", "PRAGMA foreign_keys = ON"];

/// Plan de reconstrucción para los cambios que ALTER TABLE no cubre; `None` si basta con el SQL normal.
pub async fn plan(c: &mut Conn, ch: &Change) -> Res<Option<Vec<String>>> {
    let t: &TableRef = match ch {
        Change::AddFk { new_column: Some(_), .. } => return Ok(None),
        Change::SetPk { table, .. } | Change::AddFk { table, .. } | Change::DropFk { table, .. } | Change::EditFk { table, .. } => table,
        Change::ChangeColumn { table, old, new } if Column { name: old.name.clone(), ..new.clone() } != *old => {
            if old.generated {
                return Err("Las columnas generadas solo se pueden renombrar o eliminar.".into());
            }
            table
        }
        _ => return Ok(None),
    };
    let cols = schema::columns(c, t).await?;
    let mut parts = schema::sqlite_sql(c, &t.name).await?.into_iter();
    let create = parts.next().ok_or("La tabla ya no existe.")?.1;
    let after: Vec<String> = parts.map(|p| p.1).collect();
    let body = edit(&create, ch)?;
    let mut want = cols.clone();
    let mut rename = None;
    if let Change::ChangeColumn { old, new, .. } = ch {
        for w in want.iter_mut().filter(|w| w.name == old.name) {
            *w = Column { name: old.name.clone(), ..new.clone() };
        }
        if old.name != new.name {
            rename = Some(format!("ALTER TABLE {} RENAME COLUMN {} TO {}", ident(E, &t.name), ident(E, &old.name), ident(E, &new.name)));
        }
    }
    let mut out: Vec<String> = BEFORE.iter().map(|s| s.to_string()).collect();
    out.extend(rebuild_body(&t.name, &body, &cols, &want, &after)?);
    if let Some(r) = rename {
        out.push("PRAGMA legacy_alter_table = OFF".into()); // para que índices y vistas sigan el nombre nuevo
        out.push(r);
    }
    out.extend(AFTER.iter().map(|s| s.to_string()));
    Ok(Some(out))
}

pub async fn orphans(c: &mut Conn) -> Res<usize> {
    Ok(c.texts("PRAGMA foreign_key_check").await?.len())
}

/// Ejecuta un plan de reconstrucción: entero o nada, y sin dejar filas apuntando a claves que no existen.
pub async fn run(c: &mut Conn, sqls: &[String]) -> Res<()> {
    let before = orphans(c).await.unwrap_or(usize::MAX);
    for s in sqls {
        let mut r = Ok(());
        if s == "COMMIT" && before != usize::MAX {
            r = match orphans(c).await {
                Ok(n) if n > before => Err(format!("Hay {} filas que apuntan a un registro que no existe. Corrígelas antes de crear la clave.", n - before)),
                Ok(_) => Ok(()),
                Err(m) => Err(format!("La columna de destino debe ser clave primaria o única. {m}")),
            };
        }
        if r.is_ok() {
            r = c.exec(s).await;
        }
        if r.is_err() {
            let _ = c.exec("ROLLBACK").await;
            for s in &AFTER[1..] {
                c.exec(s).await?;
            }
            return r;
        }
    }
    Ok(())
}

/// Texto comparable: sin espacios, comentarios, comillas de identificadores ni mayúsculas en palabras clave.
pub fn canon(s: &str) -> String {
    tokens(s).iter().map(|t| if t.kw.is_empty() { let x = &s[t.a..t.b]; if x.starts_with('\'') { x.to_string() } else { unquote(x).to_uppercase() } } else { t.kw.clone() }).collect::<Vec<_>>().join(" ")
}

/// Definiciones de un CREATE TABLE: (columna o vacío, tipo de restricción, texto), y las opciones finales.
pub fn segments(create: &str) -> Res<(Vec<(String, String, String)>, String)> {
    let b = parse(create)?;
    Ok((b.segs.into_iter().map(|s| (column_name(&s).unwrap_or_default(), kind(&s), s)).collect(), b.tail))
}

#[cfg(test)]
mod tests {
    use super::*;
    const T: &str = "CREATE TABLE \"a\" (id INTEGER PRIMARY KEY AUTOINCREMENT, -- la clave, sí\n b_id int NOT NULL DEFAULT (1 + 2) CONSTRAINT x REFERENCES b(id) ON DELETE SET NULL, \"c,d\" varchar(3) CHECK (length(\"c,d\") < 9) COLLATE NOCASE, UNIQUE (b_id, \"c,d\"), FOREIGN KEY (\"c,d\") REFERENCES z(q)) WITHOUT ROWID";
    fn t() -> TableRef {
        TableRef { name: "a".into(), ..Default::default() }
    }
    #[test]
    fn parsing() {
        let b = parse(T).unwrap();
        assert_eq!(b.segs.len(), 5);
        assert_eq!(b.tail, "WITHOUT ROWID");
        assert_eq!(column_name(&b.segs[2]).as_deref(), Some("c,d"));
        let (ty, cl) = clauses(&b.segs[1]);
        assert_eq!((ty.as_str(), cl.len()), ("int", 3));
        assert_eq!(cl[2], "CONSTRAINT x REFERENCES b(id) ON DELETE SET NULL");
    }
    #[test]
    fn fk_options() {
        let d = "FOREIGN KEY (a) REFERENCES \"on\".b(id) MATCH FULL ON UPDATE CASCADE ON DELETE SET NULL (a) DEFERRABLE NOT VALID";
        assert_eq!(after_ref(d), " MATCH FULL ON UPDATE CASCADE ON DELETE SET NULL (a) DEFERRABLE NOT VALID");
        assert_eq!(after_ref("REFERENCES b ON UPDATE CASCADE"), " ON UPDATE CASCADE");
        assert_eq!(after_ref("REFERENCES b"), "");
        assert_eq!(swap_delete(d, "SET NULL"), d);
        assert_eq!(swap_delete(&after_ref(d), "NO ACTION"), " MATCH FULL ON UPDATE CASCADE DEFERRABLE NOT VALID");
        assert_eq!(swap_delete(" ON UPDATE CASCADE NOT DEFERRABLE", "RESTRICT"), " ON UPDATE CASCADE ON DELETE RESTRICT NOT DEFERRABLE");
        assert_eq!(swap_delete("", "CASCADE"), " ON DELETE CASCADE");
        assert_eq!(swap_delete(" ON DELETE no action", "NO ACTION"), " ON DELETE no action");
        assert!(has_word("a AUTOINCREMENT", "AUTOINCREMENT") && !has_word("a -- AUTOINCREMENT\n 'AUTOINCREMENT'", "AUTOINCREMENT"));
    }
    #[test]
    fn edits_keep_the_rest() {
        let b = edit(T, &Change::SetPk { table: t(), columns: vec!["b_id".into()], old: None }).unwrap();
        assert_eq!(b.segs[0], "\"id\" INTEGER");
        assert_eq!(b.segs[5], "PRIMARY KEY (\"b_id\")");
        let drop = |c: &str| edit(T, &Change::DropFk { table: t(), name: "".into(), columns: vec![c.into()] }).unwrap();
        assert_eq!(drop("b_id").segs[1], "\"b_id\" int NOT NULL DEFAULT (1 + 2)");
        assert_eq!(drop("c,d").segs.len(), 4);
        let old = |c: &str| crate::schema::ForeignKey { columns: vec![c.into()], ..Default::default() };
        let fk = |c: &str, rule: &str| edit(T, &Change::EditFk { table: t(), old: old(c), columns: vec![c.into()], ref_schema: "".into(), ref_table: "z".into(), ref_columns: vec!["k".into()], on_delete: rule.into() }).unwrap();
        assert_eq!(fk("b_id", "CASCADE").segs[5], "CONSTRAINT x FOREIGN KEY (\"b_id\") REFERENCES \"z\" (\"k\") ON DELETE CASCADE");
        assert_eq!(fk("b_id", "CASCADE").segs[1], "\"b_id\" int NOT NULL DEFAULT (1 + 2)");
        assert_eq!(fk("c,d", "").segs[4], "FOREIGN KEY (\"c,d\") REFERENCES \"z\" (\"k\")");
        let old = Column { name: "c,d".into(), ..Default::default() };
        let new = Column { ty: "TEXT".into(), default: Some("'x'".into()), ..old.clone() };
        let b = edit(T, &Change::ChangeColumn { table: t(), old, new }).unwrap();
        assert_eq!(b.segs[2], "\"c,d\" TEXT NOT NULL CHECK (length(\"c,d\") < 9) COLLATE NOCASE DEFAULT 'x'");
        let new = Column { name: "n".into(), ty: "INTEGER".into(), nullable: true, ..Default::default() };
        let ch = [Change::DropColumn { table: t(), name: "b_id".into() }, Change::AddColumn { table: t(), column: new }];
        assert_eq!(amend(T, &ch, &[], &[], &["CHECK (n > 0)".into()]).unwrap(), "CREATE TABLE t (\n  id INTEGER PRIMARY KEY AUTOINCREMENT,\n  \"c,d\" varchar(3) CHECK (length(\"c,d\") < 9) COLLATE NOCASE,\n  \"n\" INTEGER,\n  FOREIGN KEY (\"c,d\") REFERENCES z(q),\n  CHECK (n > 0)\n) WITHOUT ROWID");
        assert!(!amend(T, &[], &[vec!["b_id".into(), "c,d".into()]], &[], &[]).unwrap().contains("UNIQUE"));
    }
}
