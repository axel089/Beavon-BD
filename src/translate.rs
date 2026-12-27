//! Traducción de tipos, valores por defecto y datos entre motores distintos.
use crate::{
    db::{hex, unhex, Cell, Conn, Engine, Res},
    ddl::{ident, qualified},
    io::dump_lit,
    schema::TableRef,
};
use std::collections::HashMap;

/// Tipo común a los tres motores.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Bool,
    /// Entero con signo, por bytes.
    Int(u8),
    BigUnsigned,
    /// Precisión y escala; `None` si no tiene límite.
    Dec(Option<(u32, u32)>),
    Real,
    Double,
    Char(u32),
    Var(u32),
    Text,
    Bytes,
    Date,
    Time,
    DateTime,
    /// Instante: MySQL lo guarda en UTC y PostgreSQL lo muestra con zona.
    Zoned,
    Interval,
    Json,
    Uuid,
    Enum(Vec<String>),
    /// Sin equivalente: viaja como texto.
    Other,
}
use Kind::*;

/// Enumerados de PostgreSQL: nombre del tipo y sus valores.
pub type Enums = HashMap<String, Vec<String>>;

pub async fn enums(c: &mut Conn) -> Res<Enums> {
    if c.engine() != Engine::Postgres {
        return Ok(Enums::new());
    }
    let r = c.texts("SELECT format_type(enumtypid, -1), json_agg(enumlabel ORDER BY enumsortorder) FROM pg_enum GROUP BY 1").await?;
    Ok(r.into_iter().map(|r| (r[0].clone().unwrap_or_default(), serde_json::from_str(r[1].as_deref().unwrap_or("[]")).unwrap_or_default())).collect())
}

pub fn parse(e: Engine, ty: &str, enums: &Enums) -> Kind {
    if let Some(v) = enums.get(ty) {
        return Enum(v.clone());
    }
    let t = ty.trim().to_ascii_lowercase();
    let (base, rest) = t.split_once('(').unwrap_or((&t, ""));
    let base = base.trim();
    let args: Vec<u32> = rest.split(')').next().unwrap_or("").split(',').filter_map(|x| x.trim().parse().ok()).collect();
    let n = args.first().copied();
    let dec = n.map(|p| (p, args.get(1).copied().unwrap_or(0)));
    match e {
        Engine::Mysql => {
            let word = base.split(' ').next().unwrap_or("");
            let unsigned = t.contains("unsigned");
            match word {
                "tinyint" if n == Some(1) && !unsigned => Bool,
                "tinyint" | "year" => Int(2),
                "smallint" => Int(if unsigned { 4 } else { 2 }),
                "mediumint" => Int(4),
                "int" | "integer" => Int(if unsigned { 8 } else { 4 }),
                "bigint" => if unsigned { BigUnsigned } else { Int(8) },
                "decimal" | "numeric" => Dec(Some(dec.unwrap_or((10, 0)))),
                "float" => Real,
                "double" | "real" => Double,
                "bit" => match n { None | Some(1) => Bool, Some(64) => BigUnsigned, _ => Int(8) },
                "char" => Char(n.unwrap_or(1)),
                "varchar" => Var(n.unwrap_or(255)),
                "tinytext" | "text" | "mediumtext" | "longtext" | "set" => Text,
                "enum" => Enum(labels(&ty[ty.find('(').map_or(ty.len(), |p| p + 1)..])),
                "date" => Date,
                "time" => Time,
                "datetime" => DateTime,
                "timestamp" => Zoned,
                "json" => Json,
                "uuid" => Uuid,
                w if w.contains("blob") || w.contains("binary") || ["geometry", "point", "linestring", "polygon", "multipoint", "multilinestring", "multipolygon", "geomcollection", "geometrycollection"].contains(&w) => Bytes,
                _ => Other,
            }
        }
        Engine::Postgres => match base {
            _ if t.ends_with("[]") => Other,
            "boolean" => Bool,
            "smallint" => Int(2),
            "integer" => Int(4),
            "bigint" => Int(8),
            "numeric" => Dec(dec),
            "real" => Real,
            "double precision" => Double,
            "character" => Char(n.unwrap_or(1)),
            "character varying" => n.map_or(Text, Var),
            "text" | "name" | "citext" => Text,
            "bytea" => Bytes,
            "date" => Date,
            "time" | "time without time zone" if !t.contains("with time zone") => Time,
            "timestamp" | "timestamp without time zone" | "timestamp with time zone" => if t.contains("with time zone") { Zoned } else { DateTime },
            "interval" => Interval,
            "json" | "jsonb" => Json,
            "uuid" => Uuid,
            _ => Other,
        },
        Engine::Sqlite => {
            let has = |k: &str| t.contains(k);
            if has("bool") || t == "tinyint(1)" {
                Bool
            } else if has("interval") {
                Text
            } else if has("int") && !has("point") {
                Int(8)
            } else if has("datetime") || has("timestamp") {
                if has("tz") || has("with time zone") { Zoned } else { DateTime }
            } else if has("date") {
                Date
            } else if has("time") {
                Time
            } else if has("uuid") {
                Uuid
            } else if has("json") {
                Json
            } else if has("char") {
                n.map_or(Text, Var)
            } else if has("clob") || has("text") {
                Text
            } else if has("blob") || has("binary") {
                Bytes
            } else if has("real") || has("floa") || has("doub") {
                Double
            } else if has("dec") || has("num") {
                Dec(dec)
            } else {
                Other
            }
        }
    }
}

/// Valores de `'a','it''s')`.
pub fn labels(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut inside) = (vec![], String::new(), false);
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\'' if !inside => inside = true,
            '\'' if it.peek() == Some(&'\'') => {
                it.next();
                cur.push('\'');
            }
            '\'' => {
                inside = false;
                out.push(std::mem::take(&mut cur));
            }
            c if inside => cur.push(c),
            _ => {}
        }
    }
    out
}

/// Tipo que se escribe en el destino. `key`: longitud para poder indexar un texto o binario en MySQL.
pub fn render(e: Engine, k: &Kind, key: Option<u32>) -> String {
    let fixed = |s: &str| s.to_string();
    match e {
        Engine::Mysql => match k {
            Bool => fixed("tinyint(1)"),
            Int(2) => fixed("smallint"),
            Int(4) => fixed("int"),
            Int(_) => fixed("bigint"),
            BigUnsigned => fixed("bigint unsigned"),
            Dec(d) => {
                let (p, s) = d.unwrap_or((65, 30));
                format!("decimal({},{})", p.clamp(1, 65), s.min(30))
            }
            Real | Double => fixed("double"),
            Char(n) if *n <= 255 => format!("char({n})"),
            Char(n) | Var(n) if *n <= 1000 => format!("varchar({n})"),
            Bytes => key.map_or(fixed("longblob"), |n| format!("varbinary({n})")),
            Date => fixed("date"),
            Time => fixed("time(6)"),
            DateTime => fixed("datetime(6)"),
            Zoned => fixed("timestamp(6)"),
            Json => fixed("json"),
            Uuid => fixed("char(36)"),
            Enum(v) => format!("enum({})", v.iter().map(|x| text(e, x)).collect::<Vec<_>>().join(",")),
            Char(_) | Var(_) | Text | Interval | Other => key.map_or(fixed("longtext"), |n| format!("varchar({n})")),
        },
        Engine::Postgres => match k {
            Bool => fixed("boolean"),
            Int(2) => fixed("smallint"),
            Int(4) => fixed("integer"),
            Int(_) => fixed("bigint"),
            BigUnsigned => fixed("numeric(20,0)"),
            Dec(Some((p, s))) => format!("numeric({p},{s})"),
            Dec(None) => fixed("numeric"),
            Real => fixed("real"),
            Double => fixed("double precision"),
            Char(n) => format!("character({})", n.max(&1)),
            Var(n) => format!("character varying({})", n.max(&1)),
            Bytes => fixed("bytea"),
            Date => fixed("date"),
            Time => fixed("time"),
            DateTime => fixed("timestamp"),
            Zoned => fixed("timestamptz"),
            Interval => fixed("interval"),
            Json => fixed("jsonb"),
            Uuid => fixed("uuid"),
            Enum(v) => format!("character varying({})", v.iter().map(|x| x.chars().count()).max().unwrap_or(1).max(1)),
            Text | Other => fixed("text"),
        },
        Engine::Sqlite => match k {
            Bool => fixed("BOOLEAN"),
            Int(_) => fixed("INTEGER"),
            // SQLite guarda los decimales como coma flotante: con más de 15 cifras perdería exactitud
            Dec(Some((p, s))) if *p <= 15 => format!("DECIMAL({p},{s})"),
            Real | Double => fixed("REAL"),
            Char(n) => format!("CHAR({n})"),
            Var(n) => format!("VARCHAR({n})"),
            Bytes => fixed("BLOB"),
            Date => fixed("DATE"),
            Time => fixed("TIME"),
            DateTime => fixed("DATETIME"),
            Zoned => fixed("TIMESTAMPTZ"),
            Uuid => fixed("CHAR(36)"),
            _ => fixed("TEXT"),
        },
    }
}

/// Condición que delata valores que no caben en el tipo elegido, y el tipo que se usa entonces.
fn doubt(from: Engine, to: Engine, k: &Kind, c: &str) -> Option<(String, Kind)> {
    let text = |glob: &str, f: &str| format!("{c} IS NOT NULL AND (typeof({c}) <> 'text' OR {c} NOT GLOB '{glob}' OR {f}({c}) IS NULL)");
    const D: &str = "[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]";
    Some(match (from, k) {
        (Engine::Mysql, Bool) => (format!("{c} NOT IN (0, 1)"), Int(2)),
        (Engine::Mysql, Time) if to == Engine::Postgres => (format!("{c} < '00:00:00' OR {c} >= '24:00:00'"), Interval),
        (Engine::Postgres, Zoned) if to == Engine::Mysql => (format!("{c} < '1970-01-02' OR {c} > '2038-01-18'"), DateTime),
        (Engine::Sqlite, Bool) => (format!("typeof({c}) NOT IN ('integer', 'null') OR {c} NOT IN (0, 1)"), Int(8)),
        (Engine::Sqlite, Int(_)) => (format!("typeof({c}) NOT IN ('integer', 'null')"), Double),
        // Con más cifras de las declaradas, el tipo exacto del destino redondearía
        (Engine::Sqlite, Dec(Some((p, s)))) if *s < 15 && *p < 300 => (format!("{c} IS NOT NULL AND (typeof({c}) NOT IN ('integer', 'real') OR abs({c} - round({c}, {s})) > 1e-9 * max(1, abs({c})) OR abs({c}) >= 1e{})", p.saturating_sub(*s)), Double),
        (Engine::Sqlite, Double | Dec(_)) => (format!("typeof({c}) NOT IN ('integer', 'real', 'null')"), Text),
        (Engine::Sqlite, Var(n)) => (format!("length({c}) > {n}"), Text),
        (Engine::Sqlite, Date) => (text(D, "date"), DateTime),
        (Engine::Sqlite, DateTime | Zoned) => (text(&format!("{D}*"), "datetime"), Text),
        // TIME de MySQL admite más de un día y horas negativas
        (Engine::Sqlite, Time) if to == Engine::Mysql => (format!("{c} IS NOT NULL AND (typeof({c}) <> 'text' OR NOT (ltrim({c}, '-') GLOB '[0-9][0-9]:[0-5][0-9]' OR ltrim({c}, '-') GLOB '[0-9][0-9]:[0-5][0-9]:[0-5][0-9]*' OR ltrim({c}, '-') GLOB '[0-7][0-9][0-9]:[0-5][0-9]:[0-5][0-9]*'))"), Text),
        (Engine::Sqlite, Time) => (text("[0-9][0-9]:[0-9][0-9]*", "time"), Text),
        (Engine::Sqlite, Json) => (format!("{c} IS NOT NULL AND NOT json_valid({c})"), Text),
        (Engine::Sqlite, Uuid) => (format!("length({c}) <> 36"), Text),
        _ => return None,
    })
}

/// Tipo definitivo de una columna, mirando sus valores cuando el declarado puede quedarse corto. El texto es un aviso.
pub async fn settle(c: &mut Conn, to: Engine, t: &TableRef, col: &str, first: Kind) -> Res<(Kind, Option<String>)> {
    let e = c.engine();
    let (q, i) = (qualified(e, t), ident(e, col));
    let mut k = first.clone();
    if k == BigUnsigned && to != Engine::Mysql {
        let big = any(c, &q, &format!("{i} > 9223372036854775807")).await?;
        return Ok((if big { BigUnsigned } else { Int(8) }, None));
    }
    if let (Dec(None), true) = (&k, to != Engine::Postgres && e == Engine::Postgres) {
        // numeric sin límites: se mide lo que hay, con margen
        let r = c.texts(&format!("SELECT coalesce(max(scale({i})), 0), coalesce(max(length(trunc(abs({i}))::text)), 1) FROM {q} WHERE {i}::text <> 'NaN'")).await?;
        let at = |n: usize| r[0][n].as_deref().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let (s, d) = (at(0), at(1));
        return Ok(if s > 30 || s + d > 65 {
            (Text, Some(format!("«{}.{col}» se guarda como texto: sus decimales no caben en ningún tipo numérico del destino.", t.name)))
        } else if to == Engine::Sqlite {
            (Dec(Some((s + d, s))), None)
        } else {
            let s = s.max(4);
            (Dec(Some(((s + d).max(20).min(65), s))), None)
        });
    }
    while let Some((bad, next)) = doubt(e, to, &k, &i) {
        if !any(c, &q, &bad).await? {
            break;
        }
        k = next;
    }
    let note = (k != first).then(|| format!("«{}.{col}» se copia como {} porque tiene valores que no caben en {}.", t.name, render(to, &k, None), render(to, &first, None)));
    Ok((k, note))
}

async fn any(c: &mut Conn, q: &str, cond: &str) -> Res<bool> {
    Ok(!c.texts(&format!("SELECT 1 FROM {q} WHERE {cond} LIMIT 1")).await?.is_empty())
}

fn text(e: Engine, s: &str) -> String {
    dump_lit(e, &crate::db::col("", ""), &Cell::Text(s.into()))
}

/// Valor de una celda del origen, escrito para una columna del destino.
pub fn value(to: Engine, k: &Kind, v: &Cell) -> Res<String> {
    let s = match v {
        Cell::Null => return Ok("NULL".into()),
        Cell::Blob { b, .. } if *k == Bytes => return Ok(dump_lit(to, &crate::db::col("", ""), &Cell::Blob { b: b.clone(), len: 0 })),
        Cell::Blob { b, .. } => String::from_utf8(unhex(b)?).map_err(|_| "Hay un valor binario en una columna de texto.".to_string())?,
        Cell::Text(s) | Cell::Num { n: s } => s.clone(),
    };
    let number = || !s.is_empty() && s.parse::<f64>().is_ok_and(f64::is_finite);
    Ok(match k {
        Bytes => dump_lit(to, &crate::db::col("", ""), &Cell::Blob { b: hex(s.as_bytes()), len: 0 }),
        Bool => {
            let on = !["0", "false", "f", "no", "off", ""].contains(&s.to_ascii_lowercase().as_str());
            match to {
                Engine::Postgres => if on { "TRUE" } else { "FALSE" }.into(),
                _ => if on { "1" } else { "0" }.into(),
            }
        }
        Int(_) | BigUnsigned | Dec(_) | Real | Double if to != Engine::Postgres && number() => s,
        Real | Double if to == Engine::Postgres && s.ends_with("inf") => text(to, if s.starts_with('-') { "-Infinity" } else { "Infinity" }),
        Real | Double if to == Engine::Sqlite && s.ends_with("Infinity") => if s.starts_with('-') { "-9e999" } else { "9e999" }.into(),
        // MySQL permite fechas a cero, que los demás rechazan
        Date | DateTime | Zoned if s.starts_with("0000-00-00") => "NULL".into(),
        // MariaDB no entiende el desfase horario: se escribe ya en UTC, como la sesión
        DateTime | Zoned if to == Engine::Mysql => text(to, &crate::mixed::moment(&s).unwrap_or(s)),
        Zoned if to == Engine::Sqlite => {
            let bare = s.strip_suffix("+00").unwrap_or(&s);
            text(to, &if bare.ends_with('Z') || bare.len() > 19 && bare[19..].contains(['+', '-']) { bare.to_string() } else { format!("{bare}+00:00") })
        }
        _ => text(to, &s),
    })
}

/// Traduce un valor por defecto sencillo. `None` si es una expresión propia del motor.
pub fn default(from: Engine, to: Engine, k: &Kind, d: &str) -> Option<String> {
    let mut s = d.trim();
    while let Some(x) = s.strip_prefix('(').and_then(|x| x.strip_suffix(')')) {
        s = x.trim();
    }
    let up = s.to_ascii_uppercase();
    let plain = |v: &str| {
        let v = value(to, k, &Cell::Text(v.into())).ok()?;
        // MySQL solo admite valores por defecto en textos largos si van entre paréntesis
        Some(if to == Engine::Mysql && matches!(k, Text | Json | Bytes | Other | Interval) { format!("({v})") } else { v })
    };
    if up == "NULL" || up.starts_with("NULL::") {
        return Some("NULL".into());
    }
    let now = ["CURRENT_TIMESTAMP", "NOW()", "LOCALTIMESTAMP", "TRANSACTION_TIMESTAMP()"].iter().any(|k| up.starts_with(k)) || up == "DATETIME('NOW')";
    if now || up.starts_with("CURRENT_DATE") || up.starts_with("CURDATE") || up == "DATE('NOW')" {
        return match (k, to) {
            (DateTime | Zoned, Engine::Mysql) if now => Some("CURRENT_TIMESTAMP(6)".into()),
            (DateTime | Zoned, _) if now => Some("CURRENT_TIMESTAMP".into()),
            (Date, Engine::Mysql) => Some("(CURRENT_DATE)".into()),
            (Date, _) => Some("CURRENT_DATE".into()),
            _ => None,
        };
    }
    if up == "TRUE" || up == "FALSE" {
        return plain(&up.to_ascii_lowercase());
    }
    if let Some(b) = up.strip_prefix("B'").and_then(|b| b.strip_suffix('\'')) {
        return plain(&u64::from_str_radix(b, 2).ok()?.to_string());
    }
    if let Some(h) = up.strip_prefix("_UTF8MB4 0X") {
        return plain(&String::from_utf8(unhex(&h.to_ascii_lowercase()).ok()?).ok()?);
    }
    let quoted = s.strip_prefix("_utf8mb4").unwrap_or(s);
    let (quoted, escaped) = match quoted.strip_prefix('E') { Some(q) if from == Engine::Postgres => (q, true), _ => (quoted, false) };
    if quoted.starts_with('\'') {
        // El texto entre comillas y, tras él, solo una conversión de tipo
        let mut end = None;
        let b = quoted.as_bytes();
        let mut i = 1;
        while i < b.len() {
            if b[i] == b'\'' {
                if b.get(i + 1) != Some(&b'\'') {
                    end = Some(i);
                    break;
                }
                i += 1;
            }
            i += 1;
        }
        let end = end?;
        let rest = quoted[end + 1..].trim();
        if !(rest.is_empty() || from == Engine::Postgres && rest.starts_with("::") && !rest.contains(['(', '\'', '|', '+']) || rest.starts_with("::character varying")) {
            return None;
        }
        let mut v = quoted[1..end].replace("''", "'");
        if escaped {
            v = v.replace("\\\\", "\\");
        }
        return plain(&v);
    }
    let num = s.split("::").next().unwrap_or(s).trim().trim_start_matches('(').trim_end_matches(')');
    num.parse::<f64>().is_ok().then(|| plain(num)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use Engine::*;

    #[test]
    fn types() {
        let no = Enums::new();
        for (e, t, k) in [
            (Mysql, "tinyint(1)", Bool), (Mysql, "int unsigned", Int(8)), (Mysql, "decimal(10,2)", Dec(Some((10, 2)))), (Mysql, "enum('A','it''s')", Enum(vec!["A".into(), "it's".into()])),
            (Mysql, "timestamp(3)", Zoned), (Mysql, "varbinary(9)", Bytes), (Postgres, "timestamp(3) with time zone", Zoned), (Postgres, "timestamp without time zone", DateTime),
            (Postgres, "time with time zone", Other), (Postgres, "integer[]", Other), (Postgres, "character varying(5)", Var(5)), (Postgres, "numeric", Dec(None)), (Postgres, "time without time zone", Time),
            (Sqlite, "BIGINT", Int(8)), (Sqlite, "varchar(5)", Var(5)), (Sqlite, "", Other), (Sqlite, "DECIMAL(9,2)", Dec(Some((9, 2)))), (Sqlite, "TIMESTAMPTZ", Zoned),
        ] {
            assert_eq!(parse(e, t, &no), k, "{t}");
        }
    }

    #[test]
    fn defaults() {
        assert_eq!(default(Postgres, Mysql, &Var(9), "'it''s'::character varying").unwrap(), "'it''s'");
        assert_eq!(default(Postgres, Mysql, &Text, "'x'::text").unwrap(), "('x')");
        assert_eq!(default(Mysql, Postgres, &Bool, "'1'").unwrap(), "TRUE");
        assert_eq!(default(Postgres, Sqlite, &Bool, "false").unwrap(), "0");
        assert_eq!(default(Postgres, Mysql, &Int(4), "'-1'::integer").unwrap(), "-1");
        assert_eq!(default(Mysql, Postgres, &Zoned, "CURRENT_TIMESTAMP(3)").unwrap(), "CURRENT_TIMESTAMP");
        assert_eq!(default(Postgres, Mysql, &Uuid, "gen_random_uuid()"), None);
        assert_eq!(default(Postgres, Mysql, &Text, "'a'::text || 'b'::text"), None);
        assert_eq!(default(Mysql, Sqlite, &Var(9), "_utf8mb4 0x5c27").unwrap(), r"'\'''");
    }
}
