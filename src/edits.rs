//! Cambios que sustituyen algo que ya existe: índices, claves foráneas y el contador autoincremental.
//! Se parte de la definición que guarda el servidor, para no perder lo que el diálogo no enseña.
use crate::{
    db::{Conn, Engine, Res},
    ddl::{cols, fk_rule, fk_target, ident, lit, qualified, Change},
    output::clip,
    schema::{self, ForeignKey, TableRef},
    sqlite::{after_ref, swap_delete},
};
use serde::Serialize;

/// Base en la que hay que planear el cambio: PostgreSQL solo lee el catálogo de la base conectada.
pub fn place(ch: &Change) -> &str {
    match ch {
        Change::EditIndex { table, .. } | Change::EditFk { table, .. } | Change::ResetAuto { table, .. } | Change::CopyTable { table, .. } => &table.db,
        Change::DropProgram { db, .. } => db,
        _ => "",
    }
}

pub async fn plan(c: &mut Conn, ch: &Change) -> Res<Option<Vec<String>>> {
    Ok(Some(match ch {
        Change::EditIndex { table, old, name, columns, unique } => index(c, table, old, name, columns, *unique).await?,
        Change::EditFk { old, columns, ref_schema, ref_table, ref_columns, on_delete, .. }
            if (&old.columns, &old.ref_schema, &old.ref_table, &old.ref_columns, &old.on_delete) == (columns, ref_schema, ref_table, ref_columns, on_delete) =>
        {
            return Err("No hay cambios.".into())
        }
        Change::EditFk { table, old, columns, ref_schema, ref_table, ref_columns, on_delete } if c.engine() != Engine::Sqlite => {
            let rule = fk_rule(columns, ref_columns, on_delete)?;
            let to = qualified(c.engine(), &fk_target(c.engine(), table, ref_schema, ref_table));
            let e = c.engine();
            let body = format!("FOREIGN KEY ({}) REFERENCES {to} ({})", cols(e, columns), cols(e, ref_columns));
            if e == Engine::Mysql { mysql_fk(c, table, old, columns, &body, rule).await? } else { pg_fk(c, table, old, columns == &old.columns && (ref_schema, ref_table, ref_columns) == (&old.ref_schema, &old.ref_table, &old.ref_columns), &body, rule).await? }
        }
        Change::ResetAuto { table, column, next } => reset(c, table, column, next).await?,
        Change::CopyTable { table, to, rows } => copy(c, table, to, *rows).await?,
        _ => return Ok(None),
    }))
}

async fn index(c: &mut Conn, t: &TableRef, old: &str, name: &str, columns: &[String], unique: bool) -> Res<Vec<String>> {
    let e = c.engine();
    if name.trim().is_empty() {
        return Err("Falta el nombre.".into());
    }
    if columns.is_empty() {
        return Err("Elige al menos una columna.".into());
    }
    let info = schema::table(c, t).await?;
    let i = info.indexes.iter().find(|i| i.name == old).ok_or("Ese índice ya no existe.")?;
    if !i.locked.is_empty() {
        return Err(i.locked.clone());
    }
    if name == old && unique == i.unique && columns == i.parts {
        return Err("No hay cambios.".into());
    }
    let list = columns
        .iter()
        .map(|n| {
            if i.parts.contains(n) {
                Ok(n.clone())
            } else if info.columns.iter().any(|x| x.name == *n) {
                Ok(ident(e, n))
            } else {
                Err(format!("La columna «{n}» ya no existe."))
            }
        })
        .collect::<Res<Vec<_>>>()?
        .join(", ");
    let tail = if i.tail.is_empty() { String::new() } else { format!(" {}", i.tail) };
    let (q, new, uniq) = (qualified(e, t), ident(e, name), if unique { "UNIQUE " } else { "" });
    let was = qualified(e, &TableRef { name: old.into(), ..t.clone() });
    Ok(match e {
        // Una sola orden: si la creación falla, el índice anterior sigue ahí
        Engine::Mysql => {
            let special = ["FULLTEXT ", "SPATIAL "].into_iter().find(|k| i.head.starts_with(k));
            if special.is_some() && unique {
                return Err(format!("Un índice {}no puede ser único.", special.unwrap()));
            }
            vec![format!("ALTER TABLE {q} DROP INDEX {}, ADD {}INDEX {new} ({list}){tail}", ident(e, old), special.unwrap_or(uniq))]
        }
        Engine::Postgres if i.constraint => {
            if !unique {
                return Err("Es una restricción UNIQUE: para admitir repetidos, elimínala y crea un índice normal.".into());
            }
            let note = pg_note(c, t, old, "CONSTRAINT", name).await?;
            [vec![format!("ALTER TABLE {q} DROP CONSTRAINT {}, ADD CONSTRAINT {new} {} ({list}){tail}", ident(e, old), i.head)], note].concat()
        }
        Engine::Postgres => {
            let how = i.head.split_whitespace().last().unwrap_or("btree");
            let note = pg_note(c, t, old, "INDEX", name).await?;
            [vec![format!("DROP INDEX {was}"), format!("CREATE {uniq}INDEX {new} ON {q} USING {how} ({list}){tail}")], note].concat()
        }
        Engine::Sqlite => vec![format!("DROP INDEX {was}"), format!("CREATE {uniq}INDEX {new} ON {} ({list}){tail}", ident(e, &t.name))],
    })
}

/// Repite el comentario de un índice o una restricción de PostgreSQL, que se borra con ellos.
async fn pg_note(c: &mut Conn, t: &TableRef, old: &str, what: &str, name: &str) -> Res<Vec<String>> {
    let e = Engine::Postgres;
    let (q, at) = (qualified(e, t), |n: &str| qualified(e, &TableRef { name: n.into(), ..t.clone() }));
    let (ask, on) = if what == "INDEX" {
        (format!("SELECT obj_description({}::regclass, 'pg_class')", lit(e, &at(old))), at(name))
    } else {
        (format!("SELECT obj_description(oid, 'pg_constraint') FROM pg_constraint WHERE conrelid = {}::regclass AND conname = {}", lit(e, &q), lit(e, old)), format!("{} ON {q}", ident(e, name)))
    };
    Ok(c.texts(&ask).await?.first().and_then(|r| r[0].clone()).map(|m| format!("COMMENT ON {what} {on} IS {}", lit(e, &m))).into_iter().collect())
}

async fn pg_fk(c: &mut Conn, t: &TableRef, old: &ForeignKey, same: bool, body: &str, rule: &str) -> Res<Vec<String>> {
    let e = Engine::Postgres;
    let (q, n) = (qualified(e, t), ident(e, &old.name));
    let r = c.texts(&format!("SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = {}::regclass AND contype = 'f' AND conname = {}", lit(e, &q), lit(e, &old.name))).await?;
    let def = r.first().and_then(|r| r[0].clone()).ok_or("Esa clave foránea ya no existe.")?;
    let new = if same { swap_delete(&def, rule) } else { format!("{body}{}", swap_delete(&after_ref(&def), rule)) };
    let note = pg_note(c, t, &old.name, "CONSTRAINT", &old.name).await?;
    Ok([vec![format!("ALTER TABLE {q} DROP CONSTRAINT {n}, ADD CONSTRAINT {n} {new}")], note].concat())
}

/// MySQL rechaza quitar y crear una clave con el mismo nombre en una orden, y dos órdenes sueltas podrían dejar la tabla sin clave.
/// Se sustituye por otra con un nombre provisional y luego se recupera el suyo: siempre hay una clave puesta.
async fn mysql_fk(c: &mut Conn, t: &TableRef, old: &ForeignKey, columns: &[String], body: &str, rule: &str) -> Res<Vec<String>> {
    let e = Engine::Mysql;
    let info = schema::table(c, t).await?;
    let now = info.fks.iter().find(|f| f.name == old.name).ok_or("Esa clave foránea ya no existe.")?;
    let used = c.texts(&format!("SELECT CONSTRAINT_NAME FROM information_schema.TABLE_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = {}", lit(e, &t.db))).await?;
    let taken = |n: &str| used.iter().filter_map(|r| r[0].as_deref()).chain(info.indexes.iter().map(|i| i.name.as_str())).any(|x| x.eq_ignore_ascii_case(n));
    let tmp = (2..).map(|k| format!("{}_{k}", clip(&old.name, 58))).find(|n| !taken(n)).unwrap();
    let up = if now.on_update.is_empty() || now.on_update == "NO ACTION" { String::new() } else { format!(" ON UPDATE {}", now.on_update) };
    let swap = |from: &str, to: &str| format!("ALTER TABLE {} DROP FOREIGN KEY {}, ADD CONSTRAINT {} {body} ON DELETE {rule}{up}", qualified(e, t), ident(e, from), ident(e, to));
    let mut out = vec![swap(&old.name, &tmp)];
    // El índice que MySQL creó para la clave lleva su nombre. Si ya no sirve a la nueva, se queda con él y la clave no lo puede recuperar
    let kept = info.indexes.iter().any(|i| i.name.eq_ignore_ascii_case(&old.name) && !(i.columns.len() >= columns.len() && i.columns.iter().zip(columns).all(|(a, b)| a.eq_ignore_ascii_case(b))));
    if !kept {
        out.push(swap(&tmp, &old.name));
    }
    Ok(out)
}

/// Duplica una tabla con sus campos, índices y claves foráneas. Los triggers no se copian.
async fn copy(c: &mut Conn, t: &TableRef, to: &str, rows: bool) -> Res<Vec<String>> {
    let e = c.engine();
    let to = to.trim();
    if to.is_empty() {
        return Err("Falta el nombre.".into());
    }
    let info = schema::table(c, t).await?;
    let new = TableRef { name: to.into(), ..t.clone() };
    let (q, n) = (qualified(e, t), qualified(e, &new));
    let list = cols(e, &info.columns.iter().filter(|x| !x.generated).map(|x| x.name.clone()).collect::<Vec<_>>());
    let fill = |how: &str| format!("INSERT INTO {n} ({list}){how} SELECT {list} FROM {q}");
    let mut out = vec![];
    match e {
        Engine::Mysql => {
            out.push(format!("CREATE TABLE {n} LIKE {q}"));
            // Sin este ajuste, un 0 en el campo autoincremental se cambiaría por otro número
            let zero = match info.columns.iter().find(|x| x.auto) {
                Some(a) if rows => first(c, &format!("SELECT 1 FROM {q} WHERE {} = 0 LIMIT 1", ident(e, &a.name))).await?.is_some(),
                _ => false,
            };
            if zero {
                out.push("SET @modo = @@SESSION.sql_mode, SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_AUTO_VALUE_ON_ZERO')".into());
            }
            if rows {
                out.push(fill(""));
            }
            if zero {
                out.push("SET SESSION sql_mode = @modo".into());
            }
            // El nombre de una clave es único en la base: MySQL pone uno nuevo
            for f in &info.fks {
                let rule = |k: &str, r: &str| if r.is_empty() || r == "NO ACTION" { String::new() } else { format!(" ON {k} {r}") };
                out.push(format!("ALTER TABLE {n} ADD FOREIGN KEY ({}) REFERENCES {} ({}){}{}", cols(e, &f.columns), qualified(e, &fk_target(e, t, &f.ref_schema, &f.ref_table)), cols(e, &f.ref_columns), rule("DELETE", &f.on_delete), rule("UPDATE", &f.on_update)));
            }
        }
        Engine::Postgres => {
            out.push(format!("CREATE TABLE {n} (LIKE {q} INCLUDING ALL)"));
            for x in info.columns.iter().filter(|x| x.default.as_ref().is_some_and(|d| d.starts_with("nextval("))) {
                // LIKE repite el valor por defecto y las dos tablas gastarían la misma secuencia
                let seq = qualified(e, &TableRef { name: clip(&format!("{to}_{}_seq", x.name), 60).into(), ..t.clone() });
                let col = ident(e, &x.name);
                out.push(format!("CREATE SEQUENCE {seq}"));
                out.push(format!("ALTER TABLE {n} ALTER COLUMN {col} SET DEFAULT nextval({}::regclass)", lit(e, &seq)));
                out.push(format!("ALTER SEQUENCE {seq} OWNED BY {n}.{col}"));
            }
            if rows {
                out.push(fill(if info.columns.iter().any(|x| x.auto) { " OVERRIDING SYSTEM VALUE" } else { "" }));
                for x in info.columns.iter().filter(|x| x.auto || x.default.as_ref().is_some_and(|d| d.starts_with("nextval("))) {
                    out.push(format!("SELECT setval(pg_get_serial_sequence({}, {}), COALESCE((SELECT MAX({}) FROM {n}), 0) + 1, false)", lit(e, &n), lit(e, &x.name), ident(e, &x.name)));
                }
            }
            for f in schema::pg_parts(c, t, &info.columns).await?.fks {
                out.push(format!("ALTER TABLE {n} ADD CONSTRAINT {} {}", ident(e, &f.0), f.1));
            }
        }
        Engine::Sqlite => {
            let create = schema::sqlite_sql(c, &t.name).await?.into_iter().next().ok_or("La tabla ya no existe.")?.1;
            out.push(crate::sqlite::renamed(&create, to)?);
            if rows {
                out.push(fill(""));
            }
            // El nombre de un índice es único en la base
            for i in info.indexes.iter().filter(|i| !i.primary && !i.constraint && i.locked.is_empty()) {
                let tail = if i.tail.is_empty() { String::new() } else { format!(" {}", i.tail) };
                out.push(format!("CREATE {}INDEX {} ON {} ({}){tail}", if i.unique { "UNIQUE " } else { "" }, ident(e, &format!("{to}_{}", i.name)), ident(e, to), i.parts.join(", ")));
            }
        }
    }
    Ok(out)
}

/// Contador autoincremental. Los números van como texto: JavaScript no representa los enteros grandes.
#[derive(Debug, PartialEq, Serialize)]
pub struct Auto {
    /// Valor que recibiría la próxima fila.
    pub next: String,
    /// Mayor valor de la columna; `None` si la tabla está vacía.
    pub max: Option<String>,
    /// Mayor valor que admiten la columna y su contador.
    pub limit: String,
}

/// Mayor entero que cabe en una columna de ese tipo.
fn ceiling(e: Engine, ty: &str) -> i128 {
    let t = ty.to_ascii_lowercase();
    let bits = match t.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or_default() {
        "tinyint" => 8,
        "smallint" => 16,
        "mediumint" => 24,
        "int" | "integer" if e != Engine::Sqlite => 32,
        _ => 64,
    };
    (1i128 << (bits - if t.contains("unsigned") { 0 } else { 1 })) - 1
}

async fn first(c: &mut Conn, sql: &str) -> Res<Option<String>> {
    Ok(c.texts(sql).await?.first().and_then(|r| r[0].clone()))
}

/// Secuencia de la columna, ya entre comillas.
async fn pg_sequence(c: &mut Conn, t: &TableRef, column: &str) -> Res<String> {
    let e = Engine::Postgres;
    first(c, &format!("SELECT pg_get_serial_sequence({}, {})", lit(e, &qualified(e, t)), lit(e, column)))
        .await?
        .ok_or_else(|| format!("La secuencia que usa «{column}» no es suya: puede servir a otras tablas y no se reinicia desde aquí."))
}

pub async fn auto(c: &mut Conn, t: &TableRef, column: &str) -> Res<Auto> {
    let e = c.engine();
    let info = schema::table(c, t).await?;
    let col = info.columns.iter().find(|x| x.name == column).ok_or("La columna ya no existe.")?;
    if !col.auto && !(e == Engine::Postgres && col.default.as_ref().is_some_and(|d| d.starts_with("nextval("))) {
        return Err(format!("«{column}» no es autoincremental."));
    }
    let int = |s: &str| s.parse::<i128>().ok().or_else(|| s.parse::<f64>().ok().map(|f| f as i128)); // MySQL admite autoincrementales con decimales
    let max = first(c, &format!("SELECT MAX({}) FROM {}", ident(e, column), qualified(e, t))).await?.and_then(|s| int(&s));
    let mut limit = ceiling(e, &col.ty);
    let next = match e {
        // information_schema puede dar un valor de hace un día; SHOW CREATE TABLE, no
        Engine::Mysql => info.ddl.lines().rev().find(|l| l.starts_with(')')).and_then(|l| l.split_whitespace().find_map(|w| w.strip_prefix("AUTO_INCREMENT="))).and_then(int).unwrap_or(1),
        Engine::Postgres => {
            let q = pg_sequence(c, t, column).await?;
            let r = c.texts(&format!("SELECT s.last_value, CASE WHEN s.is_called THEN p.increment ELSE 0 END, p.maximum_value FROM {q} s, pg_sequence_parameters({}::regclass) p", lit(e, &q))).await?;
            let n = |i: usize| r.first().and_then(|r| r[i].as_deref()).and_then(int).unwrap_or(0);
            limit = limit.min(n(2));
            n(0) + n(1)
        }
        Engine::Sqlite => first(c, &format!("SELECT seq FROM sqlite_sequence WHERE name = {}", lit(e, &t.name))).await?.and_then(|s| int(&s)).unwrap_or(0).max(max.unwrap_or(0)) + 1,
    };
    Ok(Auto { next: next.to_string(), max: max.map(|m| m.to_string()), limit: limit.to_string() })
}

async fn reset(c: &mut Conn, t: &TableRef, column: &str, next: &str) -> Res<Vec<String>> {
    let e = c.engine();
    let limit: i128 = auto(c, t, column).await?.limit.parse().unwrap_or(0);
    let n: i128 = next.trim().parse().map_err(|_| "Escribe un número entero.")?;
    if n < 1 || n > limit {
        return Err(format!("El valor debe estar entre 1 y {limit}."));
    }
    let name = lit(e, &t.name);
    Ok(vec![match e {
        Engine::Mysql => format!("ALTER TABLE {} AUTO_INCREMENT = {n}", qualified(e, t)),
        Engine::Postgres => format!("SELECT setval({}, {n}, false)", lit(e, &pg_sequence(c, t, column).await?)),
        // Guarda el último usado; la fila no existe hasta la primera inserción
        Engine::Sqlite if first(c, &format!("SELECT 1 FROM sqlite_sequence WHERE name = {name}")).await?.is_some() => format!("UPDATE sqlite_sequence SET seq = {} WHERE name = {name}", n - 1),
        Engine::Sqlite => format!("INSERT INTO sqlite_sequence (name, seq) VALUES ({name}, {})", n - 1),
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{apply_ddl, make_plan, tests::{all, alter, cfg}, Config};

    fn port(k: &str) -> Option<u16> {
        std::env::var(k).ok().map(|p| p.parse().unwrap())
    }
    /// El cambio se planea, pero el servidor lo rechaza.
    async fn fails(c: &mut Conn, ch: Change) {
        let p = make_plan(c, &ch).await.unwrap();
        assert!(apply_ddl(c, &p).await.is_err(), "{p:#?}");
    }
    async fn one(c: &mut Conn, sql: &str) -> String {
        first(c, sql).await.unwrap().unwrap_or_default()
    }

    /// Mismo recorrido en los tres motores sobre `padre` e `hija`, que cada prueba crea a su manera.
    async fn tour(c: &mut Conn, db: &str, schema: &str) {
        let e = c.engine();
        let t = TableRef { db: db.into(), schema: schema.into(), name: "hija".into() };
        let index = |old: &str, name: &str, columns: Vec<String>, unique| Change::EditIndex { table: t.clone(), old: old.into(), name: name.into(), columns, unique };
        let find = |l: Vec<schema::Index>, n: &str| l.into_iter().find(|i| i.name == n).unwrap_or_else(|| panic!("falta {n}"));

        // Índice: se añade una columna y lo demás queda como estaba
        let raro = find(schema::table(c, &t).await.unwrap().indexes, "raro");
        assert!(raro.locked.is_empty() && !raro.parts.is_empty(), "{raro:?}");
        alter(c, index("raro", "raro", [raro.parts.clone(), vec!["q".into()]].concat(), false)).await;
        let now = find(schema::table(c, &t).await.unwrap().indexes, "raro");
        assert_eq!((&now.parts[..raro.parts.len()], &now.tail, now.columns.last().unwrap().as_str()), (&raro.parts[..], &raro.tail, "q"));
        assert!(make_plan(c, &index("raro", "raro", now.parts.clone(), false)).await.is_err(), "sin cambios");
        assert!(make_plan(c, &index("raro", "raro", vec!["no_existe".into()], false)).await.is_err());
        // Hay valores repetidos: el índice único no se puede crear y el anterior sigue ahí
        fails(c, index("raro", "nuevo", vec!["q".into()], true)).await;
        assert_eq!(find(schema::table(c, &t).await.unwrap().indexes, "raro").parts, now.parts);
        alter(c, index("raro", "nuevo", vec!["id".into(), "q".into()], true)).await;
        let l = schema::table(c, &t).await.unwrap().indexes;
        assert!(l.iter().all(|i| i.name != "raro") && find(l, "nuevo").unique);

        // Clave foránea: cambia la regla y conserva ON UPDATE y el nombre
        let fk = |old: &ForeignKey, col: &str, to: &str, rule: &str| Change::EditFk { table: t.clone(), old: old.clone(), columns: vec![col.into()], ref_schema: "".into(), ref_table: "padre".into(), ref_columns: vec![to.into()], on_delete: rule.into() };
        let old = schema::fks(c, &t).await.unwrap().remove(0);
        assert!(make_plan(c, &fk(&old, "p_id", "id", "CASCADE")).await.is_err(), "sin cambios");
        alter(c, fk(&old, "p_id", "id", "SET NULL")).await;
        let l = schema::fks(c, &t).await.unwrap();
        assert_eq!((l.len(), &l[0].name, l[0].on_delete.as_str(), l[0].on_update.as_str()), (1, &old.name, "SET NULL", "CASCADE"));
        // `q` tiene un valor que no está en `padre`: falla y la clave de antes sigue puesta
        fails(c, fk(&l[0], "q", "id", "CASCADE")).await;
        let l = schema::fks(c, &t).await.unwrap();
        assert_eq!((l.len(), &l[0].columns[0], l[0].on_delete.as_str()), (1, &"p_id".to_string(), "SET NULL"));
        assert!(c.exec("insert into hija(p_id, q, txt) values (77, 1, 'z')").await.is_err(), "la clave ya no se comprueba");
        // Cambia de columna
        c.exec("update hija set q = 1").await.unwrap();
        alter(c, fk(&l[0], "q", "id", "CASCADE")).await;
        let l = schema::fks(c, &t).await.unwrap();
        assert_eq!((l.len(), &l[0].columns[0], l[0].on_update.as_str()), (1, &"q".to_string(), "CASCADE"));

        // Autoincremental
        let reset = |n: &str| Change::ResetAuto { table: t.clone(), column: "id".into(), next: n.into() };
        // La inserción rechazada ya gastó un número, salvo en SQLite
        let next = if e == Engine::Sqlite { "4" } else { "5" };
        assert_eq!(auto(c, &t, "id").await.unwrap(), Auto { next: next.into(), max: Some("3".into()), limit: if e == Engine::Sqlite { i64::MAX.to_string() } else { i32::MAX.to_string() } });
        for bad in ["0", "-1", "x", "1.5", "", "9223372036854775808"] {
            assert!(make_plan(c, &reset(bad)).await.is_err(), "{bad}");
        }
        alter(c, reset("50")).await;
        assert_eq!(auto(c, &t, "id").await.unwrap().next, "50");
        c.exec("insert into hija(txt) values ('nueva')").await.unwrap();
        assert_eq!(one(c, "select max(id) from hija").await, "50");
        // Por debajo del máximo: PostgreSQL repite claves; los otros siguen tras el mayor
        alter(c, reset("2")).await;
        assert_eq!(auto(c, &t, "id").await.unwrap().next, if e == Engine::Postgres { "2" } else { "51" });
        let r = c.exec("insert into hija(txt) values ('otra')").await;
        assert_eq!(r.is_err(), e == Engine::Postgres, "{r:?}");
        c.exec("delete from hija").await.unwrap();
        alter(c, reset("1")).await;
        c.exec("insert into hija(txt) values ('primera')").await.unwrap();
        assert_eq!(one(c, "select max(id) from hija").await, "1");
        assert!(auto(c, &t, "q").await.is_err());
    }

    /// La copia lleva campos, índices, claves y filas, y su contador va aparte del de la original.
    async fn copies(c: &mut Conn, db: &str, schema: &str) {
        let e = c.engine();
        let at = |n: &str| TableRef { db: db.into(), schema: schema.into(), name: n.into() };
        let old = schema::table(c, &at("hija")).await.unwrap();
        let count = async |c: &mut Conn, n: &str| one(c, &format!("select count(*) from {}", qualified(e, &at(n)))).await;
        let total = count(c, "hija").await;
        assert_ne!(total, "0");
        for (to, rows) in [("hija_copia", true), ("Otra \"copia", false)] {
            alter(c, Change::CopyTable { table: at("hija"), to: to.into(), rows }).await;
            let new = schema::table(c, &at(to)).await.unwrap();
            let shape = |t: &schema::TableInfo| (t.columns.iter().map(|x| (x.name.clone(), x.ty.clone(), x.pk, x.auto, x.nullable)).collect::<Vec<_>>(), t.indexes.len(), t.fks.iter().map(|f| (f.columns.clone(), f.ref_table.clone(), f.on_delete.clone(), f.on_update.clone())).collect::<Vec<_>>());
            assert_eq!(shape(&new), shape(&old), "{to}");
            assert_eq!(count(c, to).await, if rows { total.as_str() } else { "0" });
            let max = async |c: &mut Conn, n: &str| one(c, &format!("select coalesce(max(id), 0) from {}", qualified(e, &at(n)))).await.parse::<i64>().unwrap();
            let (was, mine) = (max(c, "hija").await, max(c, to).await);
            c.exec(&format!("insert into {} (txt) values ('nueva')", qualified(e, &at(to)))).await.unwrap();
            assert!(max(c, to).await > mine);
            assert_eq!((max(c, "hija").await, count(c, "hija").await), (was, total.clone()));
        }
        let again = Change::CopyTable { table: at("hija"), to: "hija_copia".into(), rows: true };
        fails(c, again).await;
        assert_ne!(count(c, "hija_copia").await, "0", "un nombre ocupado no toca la tabla que ya estaba");
        assert!(make_plan(c, &Change::CopyTable { table: at("hija"), to: " ".into(), rows: true }).await.is_err());
    }

    const ROWS: [&str; 2] = ["insert into padre(id) values (1), (2)", "insert into hija(p_id, q, txt) values (1, 9, 'a'), (2, 9, 'b'), (null, 9, 'c')"];

    #[tokio::test]
    async fn edits_sqlite() {
        let f = std::env::temp_dir().join(format!("castorsin-{}.db", uuid::Uuid::new_v4()));
        crate::create_sqlite(f.clone()).unwrap();
        let mut c = Conn::open(&cfg(Engine::Sqlite, 0, "", f.to_str().unwrap()), "", "").await.unwrap();
        all(&mut c, &[
            "create table padre(id integer primary key, k int unique)",
            "create table hija(id integer primary key autoincrement, p_id int constraint suya references padre on delete cascade on update cascade deferrable initially deferred, q int, txt text)",
            "create index raro on hija (txt collate nocase desc, lower(txt)) where txt <> 'x'",
        ]).await;
        all(&mut c, &ROWS).await;
        let at = |n: &str| TableRef { db: "main".into(), name: n.into(), ..Default::default() };
        // El único de `padre` es parte de la tabla, y su clave no usa AUTOINCREMENT
        let p = schema::table(&mut c, &at("padre")).await.unwrap();
        assert!(p.indexes.iter().all(|i| !i.locked.is_empty()));
        assert!(auto(&mut c, &at("padre"), "id").await.is_err());
        // Con la clave aplazada, insertar una huérfana falla al confirmar: misma comprobación que en los demás
        tour(&mut c, "main", "").await;
        copies(&mut c, "main", "").await;
        let sql = one(&mut c, "select sql from sqlite_master where name = 'hija'").await;
        assert!(sql.contains("constraint suya FOREIGN KEY (\"q\") REFERENCES \"padre\" (\"id\")") && sql.contains("deferrable initially deferred"), "{sql}");
        drop(c);
        let _ = std::fs::remove_file(f);
    }

    #[tokio::test]
    async fn edits_mysql() {
        let Some(p) = port("CASTORSIN_TEST_MYSQL") else { return };
        let k = cfg(Engine::Mysql, p, "root", "");
        let mut c = Conn::open(&k, "", "").await.unwrap();
        all(&mut c, &["drop database if exists t_ed", "create database t_ed"]).await;
        let mut c = Conn::open(&k, "", "t_ed").await.unwrap();
        all(&mut c, &[
            "create table padre(id int primary key, k int unique)",
            "create table hija(id int primary key auto_increment, p_id int, q int, txt varchar(300), fulltext key ft (txt), key raro (txt(10) desc, (lower(txt))) comment 'a, (b) \\'c\\'' invisible, constraint suya foreign key (p_id) references padre(id) on delete cascade on update cascade)",
        ]).await;
        all(&mut c, &ROWS).await;
        let t = TableRef { db: "t_ed".into(), name: "hija".into(), ..Default::default() };
        let l = schema::table(&mut c, &t).await.unwrap();
        assert!(l.indexes.iter().find(|i| i.primary).unwrap().locked.contains("llave"));
        tour(&mut c, "t_ed", "").await;
        copies(&mut c, "t_ed", "").await;
        // Un 0 en el campo autoincremental sigue siendo 0
        all(&mut c, &["create table cero(id int primary key auto_increment)", "insert into cero values (7)", "update cero set id = 0"]).await;
        alter(&mut c, Change::CopyTable { table: TableRef { db: "t_ed".into(), name: "cero".into(), ..Default::default() }, to: "cero2".into(), rows: true }).await;
        assert_eq!(one(&mut c, "select concat(id, @@sql_mode like '%ZERO%AUTO%', @@sql_mode like '%NO_AUTO_VALUE%') from cero2").await, "000");
        alter(&mut c, Change::EditIndex { table: t.clone(), old: "ft".into(), name: "ft2".into(), columns: vec!["`txt`".into()], unique: false }).await;
        assert!(one(&mut c, "select index_type from information_schema.statistics where table_schema = 't_ed' and index_name = 'ft2'").await == "FULLTEXT");
        c.exec("drop database t_ed").await.unwrap();
    }

    #[tokio::test]
    async fn edits_postgres() {
        let Some(p) = port("CASTORSIN_TEST_PG") else { return };
        let k: Config = cfg(Engine::Postgres, p, "postgres", "");
        let mut c = Conn::open(&k, "", "").await.unwrap();
        all(&mut c, &["drop database if exists t_ed", "create database t_ed"]).await;
        // Una vez con serial y otra con identidad
        for auto in ["serial primary key", "int generated always as identity primary key"] {
            let mut c = Conn::open(&k, "", "t_ed").await.unwrap();
            all(&mut c, &[
                "drop schema if exists \"Mi\" cascade", "create schema \"Mi\"", "set search_path to \"Mi\"",
                "create table padre(id int primary key, k int constraint uk unique deferrable)",
                &format!("create table hija(id {auto}, p_id int constraint suya references padre(id) on delete cascade on update cascade deferrable, q int, txt text)"),
                "create index raro on hija using btree (txt collate \"C\" desc nulls last, lower(txt) text_pattern_ops) include (p_id) with (fillfactor = 70) where txt <> 'x'",
                "comment on index raro is 'it''s'", "comment on constraint suya on hija is 'la clave'",
            ]).await;
            all(&mut c, &ROWS).await;
            tour(&mut c, "t_ed", "Mi").await;
            copies(&mut c, "t_ed", "Mi").await;
            assert_eq!(one(&mut c, "select obj_description('nuevo'::regclass, 'pg_class')").await, "it's");
            assert_eq!(one(&mut c, "select obj_description(oid, 'pg_constraint') || pg_get_constraintdef(oid) from pg_constraint where conname = 'suya'").await, "la claveFOREIGN KEY (q) REFERENCES padre(id) ON UPDATE CASCADE ON DELETE CASCADE DEFERRABLE");
            // Una restricción UNIQUE sigue siéndolo
            let t = TableRef { db: "t_ed".into(), schema: "Mi".into(), name: "padre".into() };
            let edit = |unique| Change::EditIndex { table: t.clone(), old: "uk".into(), name: "uk".into(), columns: vec!["k".into(), "id".into()], unique };
            assert!(make_plan(&mut c, &edit(false)).await.is_err());
            alter(&mut c, edit(true)).await;
            assert_eq!(one(&mut c, "select pg_get_constraintdef(oid) from pg_constraint where conname = 'uk'").await, "UNIQUE (k, id) DEFERRABLE");
        }
        c.exec("drop database t_ed").await.unwrap();
    }
}
