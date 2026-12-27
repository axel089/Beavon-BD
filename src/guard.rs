//! Qué puede ejecutar una conexión de solo lectura y qué sentencias piden confirmación en producción.
//! El servidor también lo impone (véase `Conn::open`); esto evita que el propio SQL desactive ese modo.
use crate::db::{Engine, Res};

/// Palabras del SQL con su nivel de paréntesis, sin comentarios ni textos entre comillas (dejan un hueco `""`).
fn words(e: Engine, sql: &str) -> Vec<(String, usize)> {
    let (b, my, pg) = (sql.as_bytes(), e == Engine::Mysql, e == Engine::Postgres);
    let (mut out, mut i, mut depth) = (vec![], 0, 0usize);
    let quoted = |mut i: usize, q: u8, back: bool| {
        i += 1;
        while i < b.len() && b[i] != q {
            i += if back && b[i] == b'\\' { 2 } else { 1 };
        }
        i + 1
    };
    while i < b.len() {
        let rest = &b[i..];
        let c = b[i];
        if (rest.starts_with(b"--") && (!my || rest.get(2).is_none_or(|x| x.is_ascii_whitespace()))) || (my && c == b'#') {
            i += rest.iter().position(|&x| x == b'\n').unwrap_or(rest.len());
        } else if my && (rest.starts_with(b"/*!") || rest.starts_with(b"/*M!")) {
            // MySQL sí ejecuta lo que va dentro: solo se salta la marca y el número de versión
            i += rest.iter().position(|&x| x == b'!').unwrap() + 1;
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        } else if rest.starts_with(b"/*") {
            let mut n = 1;
            i += 2;
            while i < b.len() && n > 0 {
                let step = if b[i..].starts_with(b"*/") {
                    n -= 1;
                    2
                } else if pg && b[i..].starts_with(b"/*") {
                    n += 1;
                    2
                } else {
                    1
                };
                i += step;
            }
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            let n = rest.iter().position(|x| !(x.is_ascii_alphanumeric() || matches!(x, b'_' | b'$') || *x >= 0x80)).unwrap_or(rest.len());
            let w = sql[i..i + n].to_ascii_uppercase();
            i += n;
            if pg && w == "E" && b.get(i) == Some(&b'\'') {
                i = quoted(i, b'\'', true);
            } else {
                out.push((w, depth));
            }
        } else if c == b'\'' || c == b'"' || (c == b'`' && !pg) || (c == b'[' && e == Engine::Sqlite) {
            i = quoted(i, if c == b'[' { b']' } else { c }, my && c != b'`');
            out.push((String::new(), depth));
        } else if pg && c == b'$' && !rest.get(1).is_some_and(u8::is_ascii_digit) {
            let n = rest[1..].iter().position(|x| !(x.is_ascii_alphanumeric() || *x == b'_' || *x >= 0x80)).map_or(0, |n| n + 2);
            i += 1;
            if n > 0 && rest[n - 1] == b'$' {
                let tag = &rest[..n];
                i += n - 1;
                i += b[i..].windows(n).position(|w| w == tag).map_or(b.len(), |p| p + n);
                out.push((String::new(), depth));
            }
        } else {
            match c {
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b'.' | b';' => out.push(((c as char).to_string(), depth)),
                _ => {}
            }
            i += 1;
        }
    }
    out
}

const TX: [&str; 8] = ["BEGIN", "START", "COMMIT", "END", "ROLLBACK", "ABORT", "SAVEPOINT", "RELEASE"];
/// Ajustes de sesión que la propia aplicación necesita para leer.
const SETUP: [&str; 4] = ["SET", "USE", "PRAGMA", "KILL"];
/// Funciones de PostgreSQL que actúan fuera de la transacción, donde el modo de solo lectura no llega.
const OUTSIDE: [&str; 8] = ["SET_CONFIG", "DBLINK", "DBLINK_EXEC", "DBLINK_SEND_QUERY", "LO_EXPORT", "PG_FILE_WRITE", "PG_TERMINATE_BACKEND", "PG_RELOAD_CONF"];

pub fn is_tx(e: Engine, sql: &str) -> bool {
    words(e, sql).first().is_some_and(|w| TX.contains(&w.0.as_str()))
}

/// Rechaza lo que no sea leer. `own`: el SQL lo escribe la aplicación, no el usuario.
pub fn read_only(e: Engine, sql: &str, own: bool) -> Res<()> {
    let w = words(e, sql);
    let at = |i: usize| w.get(i).map_or("", |x| x.0.as_str());
    let first = at(0);
    let has = |l: &[&str]| w.iter().any(|x| l.contains(&x.0.as_str()));
    let no = |what: &str| Err(format!("Esta conexión es de solo lectura y no admite {what}. Puedes cambiarlo en «Editar conexión»."));
    if own && (TX.contains(&first) || SETUP.contains(&first)) {
        return Ok(());
    }
    if e == Engine::Mysql && (sql.contains("/*!") || sql.contains("/*M!")) {
        return no("comentarios ejecutables (/*! … */)");
    }
    if TX.contains(&first) {
        // Sin comillas ni «;» no cabe otra sentencia ni COMMIT PREPARED
        let plain = sql.trim().trim_end_matches(';').bytes().all(|c| c.is_ascii_alphanumeric() || c.is_ascii_whitespace() || matches!(c, b'_' | b','));
        return if plain && !has(&["WRITE", "PREPARED"]) { Ok(()) } else { no("ese control de transacción") };
    }
    let read = match e {
        Engine::Mysql => ["SELECT", "WITH", "TABLE", "VALUES", "SHOW", "EXPLAIN", "DESCRIBE", "DESC", "HELP", "USE"].contains(&first) || (first == "ANALYZE" && ["FORMAT", "SELECT", "WITH"].contains(&at(1))),
        Engine::Postgres => ["SELECT", "WITH", "TABLE", "VALUES", "SHOW", "EXPLAIN"].contains(&first),
        Engine::Sqlite => ["SELECT", "WITH", "VALUES", "EXPLAIN", "PRAGMA"].contains(&first),
    };
    if !read {
        return no(if first.is_empty() { "esa orden" } else { first });
    }
    if e == Engine::Mysql && has(&["OUTFILE", "DUMPFILE"]) {
        return no("escribir archivos en el servidor");
    }
    if e == Engine::Postgres {
        if let Some(f) = w.iter().find(|x| OUTSIDE.contains(&x.0.as_str())) {
            return no(&format!("la función {}", f.0.to_lowercase()));
        }
    }
    Ok(())
}

/// Motivo por el que una sentencia merece una confirmación en producción.
pub fn risk(e: Engine, sql: &str) -> Option<&'static str> {
    let w = words(e, sql);
    let first = w.first()?.0.as_str();
    let has = |k: &str| w.iter().any(|x| x.0 == k);
    match first {
        "DROP" => return Some("Elimina el objeto y todo lo que contiene."),
        "TRUNCATE" => return Some("Borra todas las filas de la tabla."),
        "ALTER" if has("DROP") || has("TRUNCATE") => return Some("Elimina parte de la tabla, con sus datos."),
        "CREATE" | "ALTER" | "GRANT" | "REVOKE" | "SHOW" | "SET" | "COMMENT" => return None,
        "EXPLAIN" if !has("ANALYZE") => return None,
        _ => {}
    }
    w.iter().enumerate().find_map(|(i, (k, d))| {
        // FOR UPDATE, ON DUPLICATE KEY UPDATE, ON CONFLICT DO UPDATE, MERGE … THEN DELETE y t.update no son sentencias
        let before = if i == 0 { "" } else { w[i - 1].0.as_str() };
        if (k != "UPDATE" && k != "DELETE") || ["ON", "FOR", "KEY", "DO", "THEN", "."].contains(&before) {
            return None;
        }
        let filtered = w[i + 1..].iter().take_while(|x| x.1 >= *d).any(|x| x.1 == *d && x.0 == "WHERE");
        (!filtered).then_some(if k == "DELETE" { "Borra todas las filas: no lleva WHERE." } else { "Cambia todas las filas: no lleva WHERE." })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Engine::*;

    #[test]
    fn only_reads() {
        let ok = |e, s: &str| assert!(read_only(e, s, false).is_ok(), "{s}");
        let no = |e, s: &str| assert!(read_only(e, s, false).is_err(), "{s}");
        for e in [Mysql, Postgres, Sqlite] {
            for s in ["select 1", "-- hola\n (select 'delete')", "with a as (select 1) select * from a", "begin", "ROLLBACK;", "explain select 1", "rollback to savepoint a"] {
                ok(e, s);
            }
            for s in ["delete from t", "/* select */ update t set a = 1", "set x = 1", "create table a(b int)", "begin; delete from t", "", "call p()", "attach 'x' as y", "do 1", "begin read write"] {
                no(e, s);
            }
        }
        no(Mysql, "/*!50000 set session transaction read write */");
        no(Mysql, "select 1 /*M! into outfile 'x' */");
        no(Mysql, "select * from t into/**/outfile '/tmp/x'");
        no(Mysql, "analyze table t");
        no(Mysql, "--1\nselect 1; # x\n".trim_start_matches("--1\n").replace("select", "handler").as_str());
        ok(Mysql, "analyze format=json select 1");
        no(Postgres, "/* a /* b */ select 1 */ set x = 1");
        no(Postgres, "select SET_CONFIG('default_transaction_read_only', 'off', false)");
        no(Postgres, "commit prepared 'x'");
        no(Postgres, "copy t to program 'x'");
        ok(Postgres, "select $a$ set_config $a$, 'set_config'");
        ok(Sqlite, "pragma table_info(t)");
        assert!(read_only(Mysql, "SET time_zone = 'x'", true).is_ok());
        assert!(read_only(Mysql, "DROP TABLE t", true).is_err());
    }

    #[test]
    fn asks_in_production() {
        let yes = |e, s: &str| assert!(risk(e, s).is_some(), "{s}");
        let no = |e, s: &str| assert!(risk(e, s).is_none(), "{s}");
        for s in ["delete from t", "DELETE t FROM t JOIN u", "update t set a = (select b from u where u.id = 1)", "update t set a = 'where'", "delete from t -- where x", "drop table t", "truncate t", "alter table t drop column a", "with x as (select 1 where true) delete from t"] {
            for e in [Mysql, Postgres, Sqlite] {
                yes(e, s);
            }
        }
        for s in ["delete from t where id = 1", "update t set a = (select 1) where b in (select 2)", "select * from t for update", "insert into t values (1) on conflict (id) do update set a = 1", "select 'drop table t'", "create table a(b int references c on delete cascade)", "alter table t add a int"] {
            for e in [Mysql, Postgres, Sqlite] {
                no(e, s);
            }
        }
        yes(Postgres, "with d as (delete from t returning *) select * from d where a = 1");
        yes(Mysql, "/*!50000 drop table t */");
        no(Mysql, "insert into t values (1) on duplicate key update a = 1");
        no(Postgres, "explain delete from t");
        yes(Postgres, "explain analyze delete from t");
    }
}
