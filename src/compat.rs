//! Versiones viejas de los servidores: el SQL propio de la aplicación se escribe para las actuales y aquí se adapta.
//! Nunca se aplica al SQL que escribe la persona.
use crate::{db::Engine, Res};
use std::borrow::Cow;

/// 5.7.44 → 50744, 10.3.39 → 100339.
pub fn number(v: &str) -> u32 {
    // Las versiones viejas de MariaDB se anuncian como «5.5.5-10.3.39-MariaDB»
    let v = v.strip_prefix("5.5.5-").filter(|r| r.contains("MariaDB")).unwrap_or(v);
    let mut p = v.split(|c: char| !c.is_ascii_digit()).map(|x| x.parse::<u32>().unwrap_or(0));
    let mut n = || p.next().unwrap_or(0);
    n() * 10000 + n() * 100 + n()
}

/// (primera versión que ya entiende lo de la izquierda, cómo se escribe hoy, cómo se escribía)
const PG: &[(u32, &str, &str)] = &[
    (120000, "a.attgenerated <> ''", "false"),
    (110000, "i.indnkeyatts", "i.indnatts"),
    (110000, "p.prokind", "(CASE WHEN p.proisagg THEN 'a' WHEN p.proiswindow THEN 'w' ELSE 'f' END)"),
    (100000, "k.relispartition", "false"),
    (100000, "c.relispartition", "false"),
    (100000, "a.attidentity", "''::text"),
    // La caché de cada secuencia no se puede leer desde el catálogo
    (100000, "FROM pg_sequence q", "FROM (SELECT (quote_ident(sequence_schema) || '.' || quote_ident(sequence_name))::regclass::oid AS seqrelid, data_type::text::regtype::oid AS seqtypid, start_value::bigint AS seqstart, increment::bigint AS seqincrement, minimum_value::bigint AS seqmin, maximum_value::bigint AS seqmax, 1 AS seqcache, cycle_option = 'YES' AS seqcycle FROM information_schema.sequences) q"),
    (100000, "FROM pg_sequences", "FROM (SELECT n.nspname AS schemaname, c.relname AS sequencename, ((xpath('/row/v/text()', query_to_xml('SELECT CASE WHEN is_called THEN last_value END AS v FROM ' || c.oid::regclass::text, false, true, '')))[1])::text AS last_value FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'S') q"),
    (90500, "f.relnamespace::regnamespace::text", "(SELECT quote_ident(nspname) FROM pg_namespace WHERE oid = f.relnamespace)"),
    (90500, "'pg_catalog'::regnamespace", "(SELECT oid FROM pg_namespace WHERE nspname = 'pg_catalog')"),
    (90500, "'public'::regnamespace", "(SELECT oid FROM pg_namespace WHERE nspname = 'public')"),
    (90400, "unnest(p.proargtypes) WITH ORDINALITY x(t, o)", "(SELECT p.proargtypes[g] AS t, g AS o FROM generate_series(0, p.pronargs - 1) g) x"),
    (90400, "unnest(i.indkey::int2[]) WITH ORDINALITY k(n, o)", "(SELECT i.indkey[g - 1] AS n, g AS o FROM generate_series(1, i.indnatts) g) k"),
    // Una llave tiene como mucho 32 columnas
    (90400, "CROSS JOIN LATERAL unnest(x.conkey, x.confkey) WITH ORDINALITY j(l, r, o)", "JOIN generate_series(1, 32) j(o) ON j.o <= array_length(x.conkey, 1)"),
    (90400, "i.indisreplident", "false"),
    (90400, "a.attnum = j.l", "a.attnum = x.conkey[j.o]"),
    (90400, "b.attnum = j.r", "b.attnum = x.confkey[j.o]"),
    (90300, "json_agg(a.attname ORDER BY k.o)", "array_to_json(array_agg(a.attname::text ORDER BY k.o))"),
    (90300, "json_agg(enumlabel ORDER BY enumsortorder)", "array_to_json(array_agg(enumlabel::text ORDER BY enumsortorder))"),
    (90300, "json_agg(l.enumlabel ORDER BY l.enumsortorder)", "array_to_json(array_agg(l.enumlabel::text ORDER BY l.enumsortorder))"),
];

/// Adapta una consulta del catálogo. `v` = 0: versión desconocida, se deja igual.
pub fn query(e: Engine, v: u32, sql: &str) -> Cow<'_, str> {
    let mut s = Cow::Borrowed(sql);
    if v == 0 {
        return s;
    }
    match e {
        Engine::Postgres => {
            for (_, new, old) in PG.iter().filter(|r| v < r.0) {
                if s.contains(new) {
                    s = s.replace(new, old).into();
                }
            }
        }
        // MySQL 5.7.6 y MariaDB 10.2.5 trajeron las columnas generadas al catálogo
        Engine::Mysql if v < 50706 || (100000..100205).contains(&v) => {
            if s.contains("GENERATION_EXPRESSION") {
                s = s.replace("COALESCE(GENERATION_EXPRESSION,'') <> ''", "0").into();
            }
        }
        _ => {}
    }
    s
}

/// Posición de `pat` (en minúsculas) fuera de los textos entre comillas, desde `from`.
fn code_at(sql: &str, pat: &str, from: usize) -> Option<usize> {
    let (b, p) = (sql.as_bytes(), pat.as_bytes());
    let (mut i, mut text) = (0, false);
    while i < b.len() {
        match b[i] {
            b'\\' if text => i += 1,
            b'\'' => text = !text,
            _ if !text && i >= from && b.len() - i >= p.len() && b[i..i + p.len()].eq_ignore_ascii_case(p) => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Fin del paréntesis que se abre en `at`, sin contar los que haya dentro de textos.
fn closing(sql: &str, at: usize) -> Option<usize> {
    let (mut depth, mut i) = (0, at);
    loop {
        let (o, c) = (code_at(sql, "(", i), code_at(sql, ")", i)?);
        match o {
            Some(o) if o < c => (depth, i) = (depth + 1, o + 1),
            _ => (depth, i) = (depth - 1, c + 1),
        }
        if depth == 0 {
            return Some(i);
        }
    }
}

/// CREATE TABLE y ALTER TABLE de MySQL moderno para un servidor que aún no lo admite, y qué se pierde.
pub fn mysql(v: u32, sql: &str) -> (Cow<'_, str>, Vec<&'static str>) {
    let mut notes = vec![];
    if v == 0 || !["CREATE TABLE ", "ALTER TABLE "].iter().any(|p| sql.starts_with(p)) {
        return (sql.into(), notes);
    }
    let maria = v >= 100000;
    let mut s = Cow::Borrowed(sql);
    let mut lose = |n: &'static str| if !notes.contains(&n) { notes.push(n) };
    let word = |s: &str, end: usize| !s.as_bytes().get(end).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_');
    if if maria { v < 100207 } else { v < 50708 } {
        let mut from = 0;
        while let Some(at) = code_at(&s, "` json", from) {
            from = at + 6;
            if word(&s, from) {
                s.to_mut().replace_range(at + 2..from, "longtext");
                lose("Los campos JSON se guardan como texto largo: este servidor no tiene ese tipo.");
            }
        }
    }
    // Colaciones que solo existen en MySQL 8 o en MariaDB reciente
    for (pat, known) in [("utf8mb4_0900_", if maria { v >= 110401 } else { v >= 80000 }), ("utf8mb4_uca1400_", maria && v >= 101001)] {
        while let Some(at) = (!known).then(|| code_at(&s, pat, 0)).flatten() {
            let end = at + s[at..].find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(s.len() - at);
            let to = if s[at..end].ends_with("_bin") { "utf8mb4_bin" } else { "utf8mb4_unicode_ci" };
            s.to_mut().replace_range(at..end, to);
            lose("Se usa la colación utf8mb4_unicode_ci: este servidor no tiene la original.");
        }
    }
    if v < 80013 {
        while let Some(at) = code_at(&s, " default (", 0) {
            let Some(end) = closing(&s, at + 9) else { break };
            s.to_mut().replace_range(at..end, "");
            lose("Algunos valores por defecto se omiten: este servidor solo admite valores fijos.");
        }
    }
    if v < 50604 {
        for pat in ["timestamp(", "datetime(", "time("] {
            let mut from = 0;
            while let Some(at) = code_at(&s, pat, from) {
                let open = at + pat.len() - 1;
                from = open + 1;
                let Some(end) = closing(&s, open) else { break };
                if s[open + 1..end - 1].bytes().all(|c| c.is_ascii_digit()) {
                    s.to_mut().replace_range(open..end, "");
                    lose("Las fechas y horas pierden las fracciones de segundo: este servidor no las guarda.");
                }
            }
        }
    }
    (s, notes)
}

/// Adapta una sentencia de estructura que genera la aplicación.
pub fn ddl(e: Engine, v: u32, sql: &str) -> Res<Cow<'_, str>> {
    // Solo estructura: un dato o el cuerpo de una función pueden contener cualquier texto
    let ours = ["CREATE TABLE ", "ALTER TABLE ", "ALTER TYPE ", "CREATE SEQUENCE ", "CREATE SCHEMA "].iter().any(|p| sql.starts_with(p));
    if e != Engine::Postgres || v == 0 || v >= 100000 || !ours {
        return Ok(sql.into());
    }
    if sql.contains(" ADD GENERATED ") && sql.contains(" ALTER COLUMN ") {
        return Err("Este servidor es anterior a PostgreSQL 10 y no puede volver autoincremental un campo que ya existe. Crea un campo nuevo autoincremental.".into());
    }
    if v < 90400 && sql.starts_with("CREATE TABLE ") | sql.starts_with("ALTER TABLE ") {
        let (mut s, mut from) = (sql.to_string(), 0);
        while let Some(at) = code_at(&s, "\" jsonb", from) {
            s.replace_range(at + 2..at + 7, "json");
            from = at + 6;
        }
        if s != sql {
            return ddl(e, v, &s).map(|s| s.into_owned().into());
        }
    }
    // El tipo de una secuencia llegó con la 10
    let bare = Some(sql).filter(|s| s.starts_with("CREATE SEQUENCE ")).and_then(|s| [" AS bigint START", " AS integer START", " AS smallint START"].iter().find(|t| s.contains(**t)).map(|t| s.replacen(t, " START", 1)));
    let sql: Cow<'_, str> = bare.map_or(sql.into(), Cow::Owned);
    if v < 90500 {
        for (what, since, dup) in [("SEQUENCE", 90500, "duplicate_table"), ("SCHEMA", 90300, "duplicate_schema")] {
            if let Some(rest) = sql.strip_prefix(&format!("CREATE {what} IF NOT EXISTS ")).filter(|_| v < since) {
                let rest = rest.trim_end().trim_end_matches(';');
                return Ok(format!("DO $beavon$ BEGIN CREATE {what} {rest}; EXCEPTION WHEN {dup} THEN NULL; END $beavon$").into());
            }
        }
        if v < 90300 && sql.starts_with("ALTER TYPE ") {
            return Ok(sql.replacen(" ADD VALUE IF NOT EXISTS ", " ADD VALUE ", 1).into());
        }
    }
    let mut s = sql;
    for how in [" GENERATED BY DEFAULT AS IDENTITY", " GENERATED ALWAYS AS IDENTITY"] {
        while let Some(at) = s.find(how) {
            let (head, tail) = (&s[..at], &s[at + how.len()..]);
            let cut = head.rfind(' ').ok_or("Falta el tipo del campo autoincremental.")?;
            let ty = match head[cut + 1..].to_ascii_lowercase().as_str() {
                "bigint" | "int8" => "bigserial",
                "smallint" | "int2" => "smallserial",
                _ => "serial",
            };
            s = format!("{} {ty}{tail}", &head[..cut]).into();
        }
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        for (s, n) in [("5.5.62", 50562), ("5.7.44-log", 50744), ("8.0.39", 80039), ("5.5.5-10.3.39-MariaDB-log", 100339), ("11.8.10-MariaDB", 110810)] {
            assert_eq!(number(s), n);
        }
    }

    #[test]
    fn rewrites() {
        let q = "SELECT a.attidentity <> '' FROM x WHERE NOT k.relispartition";
        assert_eq!(query(Engine::Postgres, 170004, q), q);
        assert_eq!(query(Engine::Postgres, 0, q), q);
        assert_eq!(query(Engine::Postgres, 90224, q), "SELECT ''::text <> '' FROM x WHERE NOT false");
        let d = |v, s| ddl(Engine::Postgres, v, s).unwrap().into_owned();
        assert_eq!(d(90624, "CREATE TABLE t (\n  id bigint GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n  b integer GENERATED ALWAYS AS IDENTITY\n)"), "CREATE TABLE t (\n  id bigserial NOT NULL,\n  b serial\n)");
        assert_eq!(d(90624, "INSERT INTO t VALUES (' GENERATED ALWAYS AS IDENTITY')"), "INSERT INTO t VALUES (' GENERATED ALWAYS AS IDENTITY')");
        assert!(d(90224, "CREATE SCHEMA IF NOT EXISTS \"x\";\n").starts_with("DO $beavon$ BEGIN CREATE SCHEMA \"x\"; EXCEPTION"));
        assert_eq!(d(90624, "CREATE SEQUENCE IF NOT EXISTS s AS bigint START WITH 5;\n\n"), "CREATE SEQUENCE IF NOT EXISTS s START WITH 5;\n\n");
        assert_eq!(d(90224, "CREATE TABLE t (\"a\" jsonb, \"b\" bigint GENERATED BY DEFAULT AS IDENTITY)"), "CREATE TABLE t (\"a\" json, \"b\" bigserial)");
        let new = "CREATE TABLE t (`a` json, `b` text COLLATE utf8mb4_0900_ai_ci DEFAULT ('x)' ), `c` datetime(6), `d` text COMMENT '` json default (1) time(3)') COLLATE=utf8mb4_0900_bin";
        assert_eq!(mysql(80039, new), (new.into(), vec![]));
        let (s, n) = mysql(50562, new);
        assert_eq!((&*s, n.len()), ("CREATE TABLE t (`a` longtext, `b` text COLLATE utf8mb4_unicode_ci, `c` datetime, `d` text COMMENT '` json default (1) time(3)') COLLATE=utf8mb4_bin", 4));
        assert_eq!(mysql(110810, new).1.len(), 0);
        assert!(ddl(Engine::Postgres, 90600, "ALTER TABLE t ALTER COLUMN a ADD GENERATED BY DEFAULT AS IDENTITY").is_err());
    }
}
