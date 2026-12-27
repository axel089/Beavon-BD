//! Qué SQL puede ejecutarse en la copia de una simulación sin alcanzar la base original ni el resto del servidor.
//!
//! Se rechaza todo lo que no se reconoce. Cada sentencia se divide en piezas igual que lo haría el servidor y se admite
//! solo si su orden está en la lista, si no nombra otra base y si no llama a funciones que actúan fuera de la copia.
//! Donde el texto admite dos lecturas (cadenas partidas, escapes, comentarios ejecutables) también se rechaza.
use crate::db::{Conn, Engine, Res};
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq)]
enum T {
    /// Palabra sin comillas, en minúsculas.
    Word(String),
    /// Identificador entre comillas.
    Name(String),
    Str(String),
    /// Cadena con escapes de PostgreSQL (E'…'): su contenido no se interpreta aquí.
    Esc,
    Sym(char),
}

#[derive(Clone, Debug)]
struct Tok {
    t: T,
    at: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Control de transacción: la copia ya aísla y al aplicar se usa una sola transacción.
    Skip,
    Read,
    Rows,
    Shape,
    Call,
    Var,
}

/// Lo que hay en el servidor y no se debe tocar.
#[derive(Default)]
pub struct Env {
    pub engine: Option<Engine>,
    /// Todas las bases, normalizadas. También la copia: en ella nada necesita nombrarla.
    dbs: HashSet<String>,
    /// Rutinas de la copia, en minúsculas.
    routines: HashSet<String>,
    /// MySQL: funciones externas del servidor. PostgreSQL: funciones que actúan fuera de la base.
    outside: Option<HashSet<String>>,
}

/// Órdenes que nunca se admiten, tampoco tras THEN, ELSE o DO.
const BAD: &str = "analyze attach backup binlog cache change checkpoint checksum clone cluster copy deallocate detach discard execute explain flush grant handler help import install kill listen load lock notify optimize pragma prepare purge reassign refresh_all reindex repair reset restart revoke security shutdown stop uninstall unlisten unlock use vacuum xa";
const TX: [&str; 11] = ["begin", "start", "transaction", "commit", "work", "end", "deferred", "immediate", "exclusive", "read", "write"];

/// Funciones y palabras de MySQL y MariaDB que pueden ir seguidas de un paréntesis. Lo que no esté podría ser una función externa.
const MY_CALLS: &str = "abs acos adddate addtime add_months aes_decrypt aes_encrypt against all and any any_value array as ascii asin atan atan2 avg benchmark between bigint bin binary bin_to_uuid bit bit_and bit_count bit_length bit_or bit_xor blob by cast ceil ceiling char character character_length char_length charset check chr coalesce coercibility collate collation column column_add column_check column_create column_delete column_exists column_get column_json column_list columns compress concat concat_ws connection_id constraint conv convert convert_tz cos cot count crc32 crc32c cume_dist curdate current_date current_role current_time current_timestamp current_user curtime database date date_add date_format date_sub datediff datetime day dayname dayofmonth dayofweek dayofyear dec decimal decode default degrees dense_rank distinct div double elt else encode encrypt enum except exists exp export_set extract extractvalue field find_in_set first_value fixed float floor format format_bytes format_pico_time found_rows from from_base64 from_days from_unixtime geomcollection geometrycollection get_format greatest group group_concat grouping having hex hour icu_version if ifnull in index inet6_aton inet6_ntoa inet_aton inet_ntoa inner insert instr int integer intersect interval is is_ipv4 is_ipv4_compat is_ipv4_mapped is_ipv6 is_uuid isnull join json_array json_array_append json_array_insert json_arrayagg json_arrow json_compact json_contains json_contains_path json_depth json_detailed json_equals json_exists json_extract json_insert json_keys json_length json_loose json_merge json_merge_patch json_merge_preserve json_normalize json_object json_object_filter_keys json_object_to_array json_objectagg json_overlaps json_pretty json_query json_quote json_remove json_replace json_schema_valid json_schema_validation_report json_search json_set json_storage_free json_storage_size json_table json_type json_unquote json_valid json_value key lag last_day last_insert_id last_value lastval lateral lcase lead least left length lengthb less like limit linestring list ln locate localtime localtimestamp log log10 log2 longblob longtext lower lpad ltrim make_set makedate maketime match max md5 median mediumblob mediumint mediumtext member microsecond mid min minute mod mode month monthname multilinestring multipoint multipolygon name_const national natural_sort_key nchar nextval not now nth_value ntile nullif numeric nvarchar nvl nvl2 oct octet_length of old_password on or ord order over partition password percent_rank percentile_cont percentile_disc period_add period_diff pi point polygon position pow power primary quarter quote radians rand random_bytes range rank real regexp regexp_instr regexp_like regexp_replace regexp_substr repeat replace return returns reverse right rlike rollup round row row_count row_number rpad rtrim schema sec_to_time second select separator session_user set setval sformat sha sha1 sha2 sign sin sleep smallint some soundex sounds space sqrt statement_digest statement_digest_text std stddev stddev_pop stddev_samp str_to_date strcmp subdate substr substring substring_index subtime sum sysdate system_user sys_guid tan text then time time_format time_to_sec timediff timestamp timestampadd timestampdiff tinyblob tinyint tinytext to_base64 to_char to_date to_days to_seconds trim trim_oracle truncate ucase uncompress uncompressed_length unhex union unique unix_timestamp unsigned until update updatexml upper user using utc_date utc_time utc_timestamp uuid uuid_short uuid_to_bin uuid_v4 uuid_v7 validate_password_strength value values var_pop var_samp varbinary varchar variance vector version week weekday weekofyear weight_string when where while within xor year yearweek then elseif case mbrcontains mbrcoveredby mbrcovers mbrdisjoint mbrequal mbrequals mbrintersects mbroverlaps mbrtouches mbrwithin vec_distance vec_distance_cosine vec_distance_euclidean vec_fromtext vec_totext string_to_vector vector_to_string vector_dim to_vector from_vector force ignore straight_join minus";
/// Funciones externas que MySQL 8 trae o instala con sus componentes y que cambian el servidor. Refuerza la lista leída del servidor.
const MY_OUTSIDE: [&str; 14] = ["innodb_redo", "innodb_set", "asynchronous_connection", "group_replication", "keyring", "mysqlx", "version_tokens", "sys_e", "sys_g", "sys_s", "audit_", "firewall", "mysql_", "service_"];

/// Funciones volátiles de PostgreSQL que solo afectan a la sesión o a la propia base.
const PG_SAFE: &str = "random random_normal clock_timestamp timeofday gen_random_uuid uuidv4 uuidv7 nextval currval lastval setval setseed pg_sleep current_query system bernoulli array_sample array_shuffle suppress_redundant_updates_trigger tsvector_update_trigger tsvector_update_trigger_column uuid_generate_v1 uuid_generate_v1mc uuid_generate_v4 gen_salt gen_random_bytes";
const PG_NAMES: [&str; 5] = ["pg_catalog", "pg_sleep", "pg_typeof", "pg_get_serial_sequence", "pg_temp"];

fn has(list: &str, w: &str) -> bool {
    list.split(' ').any(|x| x == w)
}

/// Nombre de base normalizado. Fuera de ASCII las reglas de cada servidor varían: basta con que se parezcan.
fn fold(s: &str) -> String {
    s.to_lowercase().chars().map(|c| if c.is_ascii() { c } else { '?' }).collect()
}

fn lex(e: Engine, sql: &str) -> Res<Vec<Tok>> {
    let (b, my, pg) = (sql.as_bytes(), e == Engine::Mysql, e == Engine::Postgres);
    // Cada servidor trata estos caracteres a su manera (fin de línea, espacio, comentario)
    if b.iter().enumerate().any(|(i, c)| c.is_ascii_control() && !matches!(c, b'\t' | b'\n') && !(*c == b'\r' && b.get(i + 1) == Some(&b'\n'))) {
        return Err("Contiene caracteres de control que cada servidor interpreta a su manera.".into());
    }
    let open = || "Hay una cadena o un comentario sin cerrar.".to_string();
    let word = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$') || c >= 0x80;
    /// Contenido y posición tras la comilla de cierre.
    fn quoted(b: &[u8], mut i: usize, q: u8, back: bool) -> Option<(String, usize)> {
        let mut out = vec![];
        i += 1;
        loop {
            let c = *b.get(i)?;
            if back && c == b'\\' {
                out.push(*b.get(i + 1)?);
                i += 2;
            } else if c == q {
                if q == b']' || b.get(i + 1) != Some(&q) {
                    return Some((String::from_utf8_lossy(&out).into_owned(), i + 1));
                }
                out.push(q);
                i += 2;
            } else {
                out.push(c);
                i += 1;
            }
        }
    }
    let mut out: Vec<Tok> = vec![];
    let mut i = 0;
    while i < b.len() {
        let (at, c, rest) = (i, b[i], &b[i..]);
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if (my && c == b'#') || (rest.starts_with(b"--") && (!my || rest.get(2).is_none_or(|x| x.is_ascii_whitespace()))) {
            i += rest.iter().position(|&x| x == b'\n').unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with(b"/*") {
            if my && (rest.starts_with(b"/*!") || rest[2..].to_ascii_uppercase().starts_with(b"M!")) {
                return Err("Los comentarios ejecutables (/*! … */) esconden órdenes que no se pueden revisar.".into());
            }
            let mut n = 1;
            i += 2;
            while n > 0 {
                let r = b.get(i..).filter(|r| !r.is_empty()).ok_or_else(open)?;
                (n, i) = if r.starts_with(b"*/") { (n - 1, i + 2) } else if pg && r.starts_with(b"/*") { (n + 1, i + 2) } else { (n, i + 1) };
            }
            continue;
        }
        let t = if c == b'\'' || c == b'"' || (c == b'`' && !pg) || (c == b'[' && e == Engine::Sqlite) {
            let (s, end) = quoted(b, i, if c == b'[' { b']' } else { c }, my && c != b'`').ok_or_else(open)?;
            i = end;
            if c == b'\'' || (my && c == b'"') { T::Str(s) } else { T::Name(s) }
        } else if pg && c == b'$' {
            let n = rest[1..].iter().position(|x| !(x.is_ascii_alphanumeric() || *x == b'_' || *x >= 0x80)).unwrap_or(rest.len() - 1) + 2;
            if rest.get(n - 1) == Some(&b'$') && !rest[1].is_ascii_digit() {
                let end = b[i + n..].windows(n).position(|w| w == &rest[..n]).ok_or_else(open)?;
                i += n + end + n;
                T::Str(sql[at + n..at + n + end].into())
            } else {
                i += 1;
                T::Sym('$')
            }
        } else if word(c) {
            i += rest.iter().position(|x| !word(*x)).unwrap_or(rest.len());
            let w = sql[at..i].to_lowercase();
            if pg && w == "u" && (b[i..].starts_with(b"&'") || b[i..].starts_with(b"&\"")) {
                return Err("Los textos U&'…' esconden caracteres que no se pueden revisar.".into());
            }
            if pg && w == "e" && b.get(i) == Some(&b'\'') {
                i = quoted(b, i, b'\'', true).ok_or_else(open)?.1;
                T::Esc
            } else {
                T::Word(w)
            }
        } else {
            i += 1;
            T::Sym(c as char)
        };
        // PostgreSQL une dos cadenas seguidas, y la segunda hereda los escapes de la primera
        if pg && matches!(t, T::Str(_) | T::Esc) && matches!(out.last(), Some(Tok { t: T::Str(_) | T::Esc, .. })) {
            return Err("Hay un texto partido en varias cadenas seguidas. Únelo en una sola.".into());
        }
        out.push(Tok { t, at });
    }
    Ok(out)
}

fn kw(v: &[Tok], i: usize) -> &str {
    match v.get(i) {
        Some(Tok { t: T::Word(w), .. }) => w,
        _ => "",
    }
}
/// Nombre, con o sin comillas, en minúsculas.
fn name(v: &[Tok], i: usize) -> Option<String> {
    match &v.get(i)?.t {
        T::Word(w) => Some(w.clone()),
        T::Name(n) => Some(n.to_lowercase()),
        _ => None,
    }
}
fn sym(v: &[Tok], i: usize, c: char) -> bool {
    v.get(i).is_some_and(|t| t.t == T::Sym(c))
}

/// Palabras y nombres que aparecen en un SQL, para saber qué tablas intervienen.
pub fn mentions(e: Engine, sql: &str) -> HashSet<String> {
    let v = lex(e, sql).unwrap_or_default();
    let mut out: HashSet<String> = (0..v.len()).filter_map(|i| name(&v, i)).collect();
    if e == Engine::Postgres {
        // El cuerpo de una función va dentro de una cadena
        out.extend(v.iter().filter_map(|t| if let T::Str(s) = &t.t { Some(s) } else { None }).filter(|s| s.contains(char::is_whitespace)).flat_map(|s| mentions(e, s)));
    }
    out
}

/// Valores que cambian cada vez que se ejecuta la sentencia.
pub fn volatile(e: Engine, sql: &str) -> bool {
    const L: &str = "now sysdate current_timestamp current_date current_time curdate curtime localtime localtimestamp utc_date utc_time utc_timestamp unix_timestamp rand random uuid uuid_short uuidv4 uuidv7 uuid_v4 uuid_v7 gen_random_uuid uuid_generate_v4 clock_timestamp statement_timestamp transaction_timestamp timeofday random_bytes randomblob datetime strftime julianday last_insert_id connection_id";
    mentions(e, sql).iter().any(|w| has(L, w))
}

/// MySQL: quita el nombre de la base original (`tienda.clientes` → `clientes`), que en la copia apuntaría a los datos reales.
/// Si una tabla se llama igual que la base no se puede distinguir, y se deja para que se rechace.
pub fn strip(sql: &str, db: &str, tables: &HashSet<String>) -> Res<String> {
    let v = lex(Engine::Mysql, sql)?;
    if tables.contains(&db.to_lowercase()) {
        return Ok(sql.into());
    }
    let (mut out, mut from) = (String::new(), 0);
    for i in 0..v.len() {
        if !(i > 0 && sym(&v, i - 1, '.')) && sym(&v, i + 1, '.') && i + 2 < v.len() && name(&v, i).is_some_and(|n| n == db.to_lowercase()) {
            out += &sql[from..v[i].at];
            out.push(' ');
            from = v[i + 2].at;
        }
    }
    Ok(out + &sql[from..])
}

/// SHOW CREATE de MySQL guarda particiones y opciones en comentarios ejecutables: los convierte en SQL normal, que sí se revisa.
pub fn unwrap(sql: &str) -> String {
    let b = sql.as_bytes();
    let (mut out, mut i, mut from, mut open) = (String::new(), 0, 0, false);
    while i < b.len() {
        if matches!(b[i], b'\'' | b'"' | b'`') {
            i = crate::split::skip_quoted(b, i, b[i], b[i] != b'`');
        } else if b[i..].starts_with(b"/*!") || (open && b[i..].starts_with(b"*/")) {
            out += &sql[from..i];
            out.push(' ');
            open = b[i] == b'/';
            i += if open { 3 } else { 2 };
            while open && b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            from = i;
        } else {
            i += 1;
        }
    }
    out + &sql[from.min(sql.len())..]
}

impl Env {
    /// `src` es una conexión al servidor de la base original y `copy`, a la copia, que puede estar en otro.
    pub async fn load(src: &mut Conn, copy: &mut Conn) -> Res<Env> {
        let e = copy.engine();
        let mut env = Env { engine: Some(e), ..Default::default() };
        fn one(r: Vec<Vec<Option<String>>>) -> impl Iterator<Item = String> {
            r.into_iter().filter_map(|mut r| r.swap_remove(0))
        }
        match e {
            Engine::Mysql => {
                // Las dos listas: al aplicar, el mismo SQL se ejecuta en el servidor original
                for c in [&mut *src, &mut *copy] {
                    env.dbs.extend(one(c.texts("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA").await?).map(|d| fold(&d)));
                }
                // Existen aunque esta cuenta no las vea
                env.dbs.extend(["mysql", "sys", "performance_schema", "information_schema"].map(String::from));
                env.routines = one(copy.texts("SELECT ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE()").await?).map(|n| n.to_lowercase()).collect();
                let mut found = Some(HashSet::new());
                for c in [src, copy] {
                    let mut l = c.texts("SELECT UDF_NAME FROM performance_schema.user_defined_functions").await;
                    if l.is_err() {
                        l = c.texts("SELECT name FROM mysql.func").await;
                    }
                    found = found.zip(l.ok()).map(|(mut f, l)| {
                        f.extend(one(l).map(|n| n.to_lowercase()));
                        f
                    });
                }
                env.outside = found;
            }
            Engine::Postgres => {
                // Las volátiles del sistema leen o escriben archivos, señales, ranuras… y ejecutan SQL dado como texto (query_to_xml)
                let l = one(copy.texts("SELECT DISTINCT lower(p.proname) FROM pg_proc p JOIN pg_language l ON l.oid = p.prolang WHERE p.provolatile = 'v' AND (p.pronamespace = 'pg_catalog'::regnamespace OR l.lanname NOT IN ('sql', 'plpgsql'))").await?);
                env.outside = Some(l.filter(|n| !has(PG_SAFE, n)).collect());
            }
            Engine::Sqlite => {}
        }
        Ok(env)
    }

    /// Rutinas que crea el propio script, para que las sentencias siguientes puedan llamarlas.
    pub fn learn(&mut self, sql: &str) {
        let v = lex(self.e(), sql).unwrap_or_default();
        if kw(&v, 0) != "create" {
            return;
        }
        if let Some(i) = (1..v.len().min(12)).find(|&i| ["function", "procedure"].contains(&kw(&v, i))) {
            let i = if kw(&v, i + 1) == "if" { i + 3 } else { i };
            self.routines.extend(name(&v, i + 1));
        }
    }

    fn e(&self) -> Engine {
        self.engine.unwrap_or(Engine::Sqlite)
    }

    fn external(&self, n: &str) -> bool {
        MY_OUTSIDE.iter().any(|p| n.starts_with(p)) || self.outside.as_ref().is_some_and(|l| l.contains(n))
    }

    /// Clase de la sentencia, o por qué no se puede simular.
    pub fn check(&self, sql: &str) -> Res<Kind> {
        let e = self.e();
        let v = &lex(e, sql)?[..];
        let first = (0..v.len()).find(|&i| !sym(v, i, '(')).unwrap_or(0);
        let w = kw(v, first);
        if v.is_empty() {
            return Ok(Kind::Skip);
        }
        if ["begin", "start", "commit", "end"].contains(&w) && (0..v.len()).all(|i| TX.contains(&kw(v, i))) {
            return Ok(Kind::Skip);
        }
        if ["rollback", "savepoint", "release", "abort"].contains(&w) {
            return Err("Una simulación no usa transacciones: para deshacer, pulsa «Volver a empezar».".into());
        }
        let writes = (0..v.len()).any(|i| ["insert", "update", "delete", "merge", "replace"].contains(&kw(v, i)));
        let kind = match (w, e) {
            ("select" | "values", _) => Kind::Read,
            ("with", _) => if writes { Kind::Rows } else { Kind::Read },
            ("insert" | "update" | "delete", _) => Kind::Rows,
            ("replace", Engine::Mysql | Engine::Sqlite) | ("merge", Engine::Postgres) => Kind::Rows,
            ("table" | "show", Engine::Mysql | Engine::Postgres) | ("describe" | "desc", Engine::Mysql) => Kind::Read,
            ("truncate", Engine::Mysql | Engine::Postgres) => Kind::Shape, // en MySQL confirma por su cuenta
            ("create" | "alter" | "drop", _) | ("rename", Engine::Mysql) | ("comment", Engine::Postgres) => {
                self.ddl(v, first)?;
                Kind::Shape
            }
            ("refresh", Engine::Postgres) => Kind::Rows,
            ("call", Engine::Mysql | Engine::Postgres) | ("do", Engine::Postgres) => Kind::Call,
            ("do", Engine::Mysql) => Kind::Read,
            ("set", Engine::Mysql) => {
                // Solo variables propias (@x): las demás son del servidor o cambian cómo se lee el SQL
                if !sym(v, first + 1, '@') || sym(v, first + 2, '@') {
                    return Err("SET solo se admite con variables propias (SET @x = …).".into());
                }
                self.set(v, first)?;
                Kind::Var
            }
            _ => return Err(self.why(w)),
        };
        let code = kind == Kind::Shape && (1..v.len().min(24)).any(|i| ["function", "procedure", "trigger"].contains(&kw(v, i))) && w == "create";
        match e {
            Engine::Mysql => self.mysql(v, kind, code)?,
            Engine::Postgres => self.postgres(v, w, kind, code)?,
            Engine::Sqlite => {
                if (0..v.len()).any(|i| name(v, i).is_some_and(|n| n == "load_extension")) {
                    return Err("Cargar extensiones ejecuta código fuera de la base de datos.".into());
                }
                if code {
                    let b = (0..v.len()).find(|&i| kw(v, i) == "begin").ok_or("El trigger no tiene cuerpo.")?;
                    self.body(v, b)?;
                }
            }
        }
        if !code && v.iter().any(|t| t.t == T::Sym(';')) {
            return Err("Hay más de una sentencia donde solo cabe una.".into());
        }
        Ok(kind)
    }

    fn why(&self, w: &str) -> String {
        let up = w.to_uppercase();
        match w {
            "" => "No se reconoce la orden.".into(),
            "use" => "USE cambia a otra base de datos, y la simulación solo trabaja en su copia.".into(),
            "grant" | "revoke" | "reassign" => format!("{up}: los permisos y usuarios son de todo el servidor, no de esta base de datos."),
            "explain" | "analyze" => format!("{up} no cambia la base de datos: ejecútalo en una consulta normal."),
            "attach" | "detach" => format!("{up} abre otros archivos, y la simulación solo trabaja en su copia."),
            "copy" | "load" => format!("{up} lee o escribe archivos del servidor."),
            "prepare" | "execute" => format!("{up} ejecuta SQL escrito dentro de un texto, y no se puede revisar antes."),
            _ => format!("{up} puede actuar fuera de la copia, así que no se simula."),
        }
    }

    /// CREATE, ALTER, DROP… solo de objetos que viven dentro de la base.
    fn ddl(&self, v: &[Tok], i: usize) -> Res<()> {
        let (e, verb) = (self.e(), kw(v, i));
        let mut j = i + 1;
        let solid = |j: usize| kw(v, j) == "materialized";
        if verb == "comment" {
            if kw(v, j) != "on" {
                return Err(self.why(verb));
            }
            j += 1;
        }
        loop {
            j += match kw(v, j) {
                "or" => 2,
                "temp" | "temporary" | "unique" | "fulltext" | "spatial" | "unlogged" | "recursive" | "online" | "offline" | "ignore" => 1,
                "constraint" if verb == "create" => 1,
                "algorithm" | "sql" => 3,
                "definer" => {
                    let k = j + 3;
                    if sym(v, k, '(') { 5 } else if sym(v, k, '@') { 5 } else { 3 }
                }
                "materialized" if kw(v, j + 1) == "view" => 1,
                _ => break,
            };
        }
        let kind = kw(v, j);
        let ok = match e {
            Engine::Mysql => has("table index view trigger procedure function sequence", kind) && (verb != "rename" || kind == "table"),
            Engine::Postgres => has("table index view sequence function procedure trigger type domain schema", kind) || (verb == "comment" && has("column constraint", kind)),
            Engine::Sqlite => has("table index view trigger virtual", kind),
        };
        if !ok || (solid(j) && kind != "view") {
            let what = v.get(j).map_or(String::new(), |t| match &t.t { T::Word(w) => format!(" {}", w.to_uppercase()), _ => String::new() });
            return Err(match kind {
                "event" => "Los eventos programados se ejecutan solos más tarde, y eso no se puede simular.".into(),
                "" => "No se reconoce la orden.".into(),
                _ => format!("{}{what} no se puede aislar en la copia, porque no es solo de esta base de datos.", verb.to_uppercase()),
            });
        }
        let mut n = j + 1;
        while ["if", "not", "exists", "concurrently"].contains(&kw(v, n)) {
            n += 1;
        }
        let id = name(v, n).unwrap_or_default();
        let any = |w: &str| (i..v.len()).any(|k| kw(v, k) == w);
        if any("tablespace") {
            return Err("Los espacios de tablas son de todo el servidor.".into());
        }
        match e {
            Engine::Mysql if kind == "function" => {
                // El servidor busca antes una función externa que una de la base con el mismo nombre
                if any("soname") || self.external(&id) || (verb == "drop" && self.outside.is_none()) {
                    return Err(format!("La función «{id}» puede ser una función externa de todo el servidor."));
                }
            }
            Engine::Mysql if kind == "table" => {
                for k in j..v.len() {
                    let (w, eq) = (kw(v, k), sym(v, k + 1, '='));
                    let val = match v.get(k + 1 + eq as usize).map(|t| &t.t) {
                        Some(T::Word(s) | T::Name(s) | T::Str(s)) => s.to_lowercase(),
                        _ => String::new(),
                    };
                    let away = "federated connect spider mrg_myisam merge s3 mroonga oqgraph sphinx sphinxse cassandra columnstore ndb ndbcluster sequence performance_schema";
                    if w == "engine" && (has(away, &val) || (eq && !has("innodb myisam memory heap aria csv archive blackhole", &val))) {
                        return Err(format!("El motor de tabla «{val}» puede guardar los datos fuera de la copia."));
                    }
                    if (w == "directory" && ["data", "index"].contains(&kw(v, k - 1))) || (w == "connection" && (eq || matches!(v.get(k + 1), Some(Tok { t: T::Str(_), .. })))) {
                        return Err("La tabla guardaría sus datos fuera de la copia.".into());
                    }
                }
            }
            Engine::Postgres => {
                if any("concurrently") {
                    return Err("Quita CONCURRENTLY: no se puede usar dentro de la transacción con la que se aplican los cambios.".into());
                }
                if (i..v.len()).any(|k| kw(v, k) == "owner" && kw(v, k + 1) == "to") {
                    return Err("Los propietarios son usuarios de todo el servidor.".into());
                }
                if kind == "type" && verb == "create" && kw(v, n + 1) != "as" && !(sym(v, n + 1, '.') && kw(v, n + 3) == "as") {
                    return Err("Solo se simulan tipos enumerados o compuestos.".into());
                }
                if ["function", "procedure"].contains(&kind) && verb != "drop" {
                    for k in j..v.len() {
                        if kw(v, k) == "set" && !["search_path", "schema"].contains(&kw(v, k + 1)) {
                            return Err("La función cambia ajustes de la sesión.".into());
                        }
                        let lang = match v.get(k + 1).map(|t| &t.t) {
                            Some(T::Word(s) | T::Name(s) | T::Str(s)) => s.to_lowercase(),
                            _ => String::new(),
                        };
                        if kw(v, k) == "language" && lang != "sql" && lang != "plpgsql" {
                            return Err(format!("Una función en «{lang}» puede ejecutar cualquier cosa en el servidor. Solo se simulan las de SQL y PL/pgSQL."));
                        }
                    }
                }
            }
            Engine::Sqlite if kind == "virtual" => {
                let m = (j..v.len()).find(|&k| kw(v, k) == "using").and_then(|k| name(v, k + 1)).unwrap_or_default();
                if !has("fts3 fts4 fts5 rtree rtree_i32 geopoly", &m) {
                    return Err(format!("La tabla virtual «{m}» puede leer datos de fuera de la base de datos."));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// SET de MySQL dentro de una rutina: variables locales, nunca ajustes del servidor ni del juego de caracteres.
    fn set(&self, v: &[Tok], i: usize) -> Res<()> {
        for k in i + 1..v.len() {
            if sym(v, k, ';') {
                break;
            }
            let n = name(v, k).unwrap_or_default();
            let lead = k == i + 1 || sym(v, k - 1, ',');
            if has("global persist persist_only statement", &n) || n.starts_with("character_set") || n == "sql_mode" || n == "sql_log_bin" || (lead && has("password role default resource names character charset", &n)) {
                return Err(format!("SET {} cambia ajustes del servidor o de cómo se lee el SQL.", n.to_uppercase()));
            }
        }
        Ok(())
    }

    /// Recorre las sentencias de un cuerpo (rutina, trigger o bloque) y comprueba con qué empieza cada una.
    fn body(&self, v: &[Tok], from: usize) -> Res<()> {
        let e = self.e();
        let pg = e == Engine::Postgres;
        let allowed = match e {
            Engine::Mysql => "insert update delete replace select with values set begin end if elseif else case when while repeat until loop leave iterate return declare open fetch close signal resignal get do call truncate create alter drop rename commit rollback start savepoint release for",
            Engine::Postgres => "select insert update delete merge with values table perform return raise if elsif elseif else case when while for foreach loop exit continue begin end declare exception null get assert open fetch move close call commit rollback create alter drop truncate refresh comment",
            Engine::Sqlite => "insert update delete replace select with values begin end",
        };
        #[derive(PartialEq)]
        enum At {
            No,
            /// Puede ser una sentencia o una expresión (CASE … THEN 1).
            Maybe,
            Yes,
        }
        let (mut at, mut i, mut decl) = (At::Yes, from, false);
        while i < v.len() {
            let k = kw(v, i);
            if decl {
                decl = k != "begin";
                if decl {
                    i += 1;
                    continue;
                }
                at = At::Yes;
            }
            if sym(v, i, ';') {
                at = At::Yes;
                i += 1;
                continue;
            }
            if at != At::No {
                if pg && sym(v, i, '<') && sym(v, i + 1, '<') {
                    i += 5;
                    continue;
                }
                if !pg && name(v, i).is_some() && sym(v, i + 1, ':') {
                    i += 2;
                    at = At::Yes;
                    continue;
                }
                let assign = pg && name(v, i).is_some() && [':', '=', '.', '['].iter().any(|c| sym(v, i + 1, *c));
                if (at == At::Yes && !has(allowed, k) && !assign) || (has(BAD, k) && !assign) {
                    return Err(self.why(k));
                }
                match k {
                    "create" | "alter" | "drop" | "rename" | "comment" if !assign => self.ddl(v, i)?,
                    "set" if e == Engine::Mysql => self.set(v, i)?,
                    "start" if kw(v, i + 1) != "transaction" => return Err(self.why(k)),
                    "declare" if !pg => {
                        // DECLARE … HANDLER FOR … lleva una sentencia sin separador
                        for j in i + 1..(i..v.len()).find(|&j| sym(v, j, ';')).unwrap_or(v.len()) {
                            match kw(v, j) {
                                w if w != "handler" && has(BAD, w) => return Err(self.why(w)),
                                "create" | "alter" | "drop" | "rename" => self.ddl(v, j)?,
                                "set" => self.set(v, j)?,
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                at = At::No;
            }
            match k {
                "begin" if kw(v, i + 1) == "atomic" => {
                    at = At::Yes;
                    i += 1;
                }
                "begin" | "loop" => at = At::Yes,
                "repeat" if e == Engine::Mysql && !sym(v, i + 1, '(') => at = At::Yes,
                "then" | "else" | "do" => at = At::Maybe,
                "declare" if pg => decl = true,
                _ => {}
            }
            i += 1;
        }
        Ok(())
    }

    fn mysql(&self, v: &[Tok], kind: Kind, code: bool) -> Res<()> {
        for i in 0..v.len() {
            if ["outfile", "dumpfile"].contains(&kw(v, i)) {
                return Err("INTO OUTFILE escribe archivos en el servidor.".into());
            }
            let n = match &v[i].t {
                T::Word(s) | T::Name(s) | T::Str(s) => fold(s),
                _ => continue,
            };
            // En `a.base.b`, el del medio es una tabla
            let middle = i > 1 && sym(v, i - 1, '.') && name(v, i - 2).is_some();
            if sym(v, i + 1, '.') && !middle && self.dbs.contains(&n) && !(n == "information_schema" && kind == Kind::Read) {
                return Err(format!("Usa la base de datos «{n}», y la simulación solo trabaja en su copia."));
            }
        }
        if code {
            let find = |w: &str| (0..v.len()).find(|&i| kw(v, i) == w);
            let start = if let Some(i) = (0..v.len()).find(|&i| kw(v, i) == "each" && kw(v, i + 1) == "row") {
                if ["follows", "precedes"].contains(&kw(v, i + 2)) { i + 4 } else { i + 2 }
            } else {
                // Tras los parámetros, las características de la rutina
                let open = (0..v.len()).find(|&i| sym(v, i, '(') && i > 1 && !["current_user"].contains(&kw(v, i - 1))).ok_or("No se reconoce la rutina.")?;
                let mut i = close(v, open).ok_or("No se reconoce la rutina.")? + 1;
                if kw(v, i) == "returns" {
                    let end = [find("begin"), find("return")].into_iter().flatten().filter(|&x| x > i).min().ok_or("La función no devuelve nada.")?;
                    if let Some(w) = (i..end).map(|k| kw(v, k)).find(|w| has(BAD, w) || has("create alter drop rename set insert update delete replace call truncate do", w)) {
                        return Err(self.why(w));
                    }
                    end
                } else {
                    while has("comment language sql not deterministic contains no reads modifies data security definer invoker", kw(v, i)) || matches!(v.get(i), Some(Tok { t: T::Str(_), .. })) {
                        i += 1;
                    }
                    i
                }
            };
            self.body(v, start)?;
        }
        self.calls(v, code)
    }

    /// Una función que no es del motor ni de la copia puede ser externa y actuar en todo el servidor.
    fn calls(&self, v: &[Tok], code: bool) -> Res<()> {
        let table = !code && ["create", "alter"].contains(&kw(v, 0));
        // Las columnas de una tabla o un índice no pueden llamar a funciones externas; un SELECT sí
        let from = if table { (0..v.len()).find(|&i| kw(v, i) == "select" || kw(v, i) == "with").unwrap_or(v.len()) } else { 0 };
        for i in from..v.len() {
            let Some(n) = name(v, i).filter(|_| sym(v, i + 1, '(')) else { continue };
            let before = if i == 0 { "" } else { kw(v, i - 1) };
            if has("into table exists view as with recursive references key index procedure constraint trigger insert replace ignore", before) || (before == "function" && !self.external(&n)) {
                continue;
            }
            // Una expresión WITH a (…), b (…) AS (
            if close(v, i + 1).is_some_and(|c| kw(v, c + 1) == "as" && sym(v, c + 2, '(')) {
                continue;
            }
            let quoted = matches!(v[i].t, T::Name(_));
            let own = self.routines.contains(&n);
            if self.external(&n) || !(own || (!quoted && (has(MY_CALLS, &n) || n.starts_with("st_")))) {
                return Err(format!("No se reconoce la función «{n}»: podría ser externa y actuar en todo el servidor."));
            }
        }
        Ok(())
    }

    fn postgres(&self, v: &[Tok], w: &str, kind: Kind, code: bool) -> Res<()> {
        self.pg_names(v, kind != Kind::Read)?;
        let routine = w == "do" || (code && !(1..6).any(|i| kw(v, i) == "trigger"));
        if !routine {
            // CREATE TRIGGER … EXECUTE FUNCTION
            if let Some(i) = (0..v.len()).find(|&i| kw(v, i) == "execute") {
                if !(code && ["function", "procedure"].contains(&kw(v, i + 1))) {
                    return Err(self.why("execute"));
                }
            }
            return Ok(());
        }
        if v.iter().any(|t| t.t == T::Esc) {
            return Err("El cuerpo usa una cadena E'…' con escapes que no se pueden revisar. Usa $$ … $$.".into());
        }
        if w == "do" {
            if let Some(i) = (0..v.len()).find(|&i| kw(v, i) == "language" && kw(v, i + 1) != "plpgsql") {
                return Err(format!("El bloque DO usa «{}», que puede ejecutar cualquier cosa en el servidor.", name(v, i + 1).unwrap_or_default()));
            }
        }
        let mut found = false;
        for (i, t) in v.iter().enumerate() {
            let T::Str(s) = &t.t else { continue };
            if w == "do" || kw(v, i - 1) == "as" {
                if sym(v, i + 1, ',') {
                    return Err("Una función con biblioteca externa se ejecuta fuera de la copia.".into());
                }
                found = true;
                let b = lex(Engine::Postgres, s)?;
                self.pg_names(&b, true)?;
                self.body(&b, 0)?;
                self.dynamic(&b)?;
            }
        }
        if !found && w != "do" {
            // Cuerpo escrito sin comillas: RETURN … o BEGIN ATOMIC … END
            let i = (0..v.len()).find(|&i| kw(v, i) == "return" || (kw(v, i) == "begin" && kw(v, i + 1) == "atomic")).ok_or("No se encuentra el cuerpo de la función.")?;
            self.body(v, i)?;
            self.dynamic(v)?;
        }
        Ok(())
    }

    fn dynamic(&self, v: &[Tok]) -> Res<()> {
        let hit = (0..v.len()).any(|i| kw(v, i) == "execute" && !["function", "procedure"].contains(&kw(v, i + 1)));
        if hit {
            return Err("El código ejecuta SQL escrito dentro de un texto (EXECUTE), y no se puede revisar antes.".into());
        }
        Ok(())
    }

    fn pg_names(&self, v: &[Tok], writes: bool) -> Res<()> {
        for i in 0..v.len() {
            let Some(n) = name(v, i) else { continue };
            // Basta con nombrarla: un operador o un trigger pueden llamarla sin paréntesis
            if self.outside.as_ref().is_some_and(|l| l.contains(&n)) || n.starts_with("dblink") {
                return Err(format!("La función «{n}» actúa fuera de la copia."));
            }
            // pg_database, pg_authid… son comunes a todo el servidor y un superusuario puede modificarlas
            if writes && n.starts_with("pg_") && !PG_NAMES.contains(&n.as_str()) {
                return Err(format!("«{n}» es del catálogo del servidor, común a todas las bases de datos."));
            }
        }
        Ok(())
    }
}

/// Paréntesis que cierra el de la posición `i`.
fn close(v: &[Tok], i: usize) -> Option<usize> {
    let mut n = 0;
    (i..v.len()).find(|&k| {
        n += sym(v, k, '(') as i32 - sym(v, k, ')') as i32;
        n == 0
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Engine::*;

    fn env(e: Engine) -> Env {
        let set = |l: &[&str]| l.iter().map(|s| s.to_string()).collect();
        Env {
            engine: Some(e),
            dbs: set(&["tienda", "otra", "mysql", "sys", "information_schema", "performance_schema"]),
            routines: set(&["mi_fn", "mi_proc"]),
            outside: Some(set(&["lo_export", "query_to_xml", "pg_terminate_backend", "set_config", "pg_notify", "udf_mala"])),
        }
    }
    fn all(e: Engine, ok: bool, l: &[&str]) {
        for s in l {
            let r = env(e).check(s);
            assert_eq!(r.is_ok(), ok, "{e:?}: {s}\n{r:?}");
        }
    }

    #[test]
    fn mysql_escapes() {
        all(Mysql, false, &[
            "UPDATE tienda.clientes SET a = 1", "UPDATE `tienda` . `clientes` SET a = 1", "UPDATE TIENDA/**/.clientes SET a=1", "DELETE FROM clientes USING clientes JOIN otra.x", "UPDATE \"tienda\".x SET a = 1",
            "USE otra", "DROP DATABASE tienda", "CREATE SCHEMA x", "ALTER DATABASE tienda CHARACTER SET latin1", "CREATE USER a", "DROP USER a", "GRANT ALL ON *.* TO a", "SET GLOBAL max_connections = 1", "SET @a = 1, GLOBAL x = 2",
            "SET @@global.x = 1", "SET PASSWORD = 'x'", "SET NAMES gbk", "SET sql_mode = 'ANSI_QUOTES'", "SELECT 1 INTO OUTFILE '/tmp/x'", "SELECT 1 INTO DUMPFILE 'x'", "LOAD DATA INFILE 'x' INTO TABLE t", "/*!50000 DROP DATABASE tienda */",
            "SELECT 1 /*! INTO OUTFILE 'x' */", "SELECT 1 /*M! INTO OUTFILE 'x' */", "SELECT 1; DROP DATABASE tienda", "PREPARE s FROM 'DROP DATABASE tienda'", "EXECUTE IMMEDIATE 'DROP DATABASE tienda'", "EXECUTE s", "KILL 3", "SHUTDOWN", "FLUSH TABLES", "RESET MASTER",
            "LOCK TABLES t WRITE", "INSTALL PLUGIN x SONAME 'y'", "CREATE FUNCTION f RETURNS INT SONAME 'x.dll'", "DROP FUNCTION udf_mala", "CREATE FUNCTION udf_mala() RETURNS INT RETURN 1", "SELECT udf_mala('x')", "SELECT innodb_redo_log_archive_start('x','y')", "SELECT desconocida(1)",
            "SELECT `now`(1)", "CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO DELETE FROM t", "CREATE TABLE t (a int) ENGINE=FEDERATED CONNECTION='mysql://x'", "CREATE TABLE t (a int) ENGINE FEDERATED", "CREATE TABLE t (a int) DATA DIRECTORY = '/x'", "ALTER TABLE t DISCARD TABLESPACE",
            "RENAME TABLE a TO otra.a", "ALTER TABLE a RENAME otra.b", "CREATE TABLE a LIKE otra.b", "ALTER TABLE a ADD FOREIGN KEY (x) REFERENCES otra.p (id)", "RENAME USER a TO b", "TRUNCATE otra.t", "CALL otra.p()", "CALL sys.ps_setup_enable_consumer('x')",
            "CREATE TRIGGER t AFTER INSERT ON a FOR EACH ROW INSERT INTO otra.log VALUES (1)", "CREATE TRIGGER t AFTER INSERT ON a FOR EACH ROW SET GLOBAL x = 1", "CREATE PROCEDURE p() SHUTDOWN", "CREATE PROCEDURE p() COMMENT 'x' GRANT ALL ON *.* TO a",
            "CREATE PROCEDURE p() BEGIN SET @s = CONCAT('DROP DATA','BASE tienda'); PREPARE x FROM @s; EXECUTE x; END", "CREATE PROCEDURE p() BEGIN IF 1 THEN FLUSH LOGS; END IF; END", "CREATE PROCEDURE p() SELECT 1; SHUTDOWN", "CREATE PROCEDURE p() SELECT 1; DROP DATABASE otra",
            "CREATE PROCEDURE p() BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION KILL 1; SELECT 1; END", "CREATE PROCEDURE p() l: BEGIN DROP USER a; END", "CREATE PROCEDURE p() BEGIN DROP FUNCTION udf_mala; END", "INSERT INTO t SELECT * FROM mysql.user", "UPDATE performance_schema.setup_consumers SET enabled = 1",
            "HANDLER t OPEN", "XA START 'a'", "BEGIN NOT ATOMIC DROP DATABASE otra; END", "SELECT LOAD_FILE('x')", "SELECT GET_LOCK('x', 1)", "INSERT INTO t VALUES ('a\u{b}')", "SELECT 'sin cerrar", "SELECT 1 -- x\rDROP TABLE t", "SELECT NEXTVAL(tienda.s)", "ANALYZE TABLE t", "ROLLBACK",
        ]);
    }

    #[test]
    fn mysql_normal() {
        all(Mysql, true, &[
            "UPDATE clientes c SET c.nombre = UPPER(c.nombre), c.email = NULL WHERE c.id IN (1, 2)", "INSERT INTO clientes (nombre) VALUES ('tienda.x -- no')", "INSERT clientes (a) VALUES (1) ON DUPLICATE KEY UPDATE a = VALUES(a)",
            "CREATE TABLE nueva (id INT PRIMARY KEY, engine VARCHAR(10), KEY k (engine)) ENGINE = InnoDB", "CREATE TABLE n AS SELECT id, COUNT(*) FROM c GROUP BY id", "ALTER TABLE a ADD COLUMN x DECIMAL(10,2) DEFAULT 0, ADD INDEX i (x)", "DROP TABLE IF EXISTS a, b",
            "CREATE INDEX i ON t (a, b)", "CREATE OR REPLACE VIEW v AS SELECT a.id FROM a JOIN b ON a.id = b.id", "TRUNCATE TABLE a", "RENAME TABLE a TO b", "SET @x = 5", "SELECT @x := mi_fn(3)", "CALL mi_proc(1)", "BEGIN", "START TRANSACTION", "COMMIT", "SHOW TABLES",
            "WITH x (n) AS (SELECT 1), y (m) AS (SELECT 2) SELECT * FROM x, y", "SELECT TABLE_NAME FROM information_schema.TABLES", "SELECT CASE WHEN a THEN 'x' ELSE REPLACE(b, 'a', 'b') END FROM t", "DROP FUNCTION IF EXISTS mi_fn", "SELECT ST_X(p) FROM t",
            "CREATE TRIGGER t BEFORE INSERT ON a FOR EACH ROW SET NEW.x = UPPER(NEW.x)", "CREATE DEFINER=`root`@`localhost` FUNCTION f(a INT) RETURNS DECIMAL(10,2) DETERMINISTIC RETURN a * 2",
            "CREATE PROCEDURE p(IN a INT, OUT b VARCHAR(20)) READS SQL DATA BEGIN DECLARE done INT DEFAULT 0; DECLARE c CURSOR FOR SELECT id FROM t; DECLARE CONTINUE HANDLER FOR NOT FOUND SET done = 1; OPEN c; bucle: LOOP FETCH c INTO b; IF done THEN LEAVE bucle; END IF; UPDATE t SET x = CASE WHEN a > 1 THEN 1 ELSE 2 END; END LOOP; CLOSE c; WHILE a < 3 DO SET a = a + 1; END WHILE; END",
        ]);
        assert_eq!(unwrap("CREATE TABLE t (a int COMMENT '/*!1 x */') ENGINE=InnoDB\n/*!50100 PARTITION BY HASH (a) */;").replace("  ", " "), "CREATE TABLE t (a int COMMENT '/*!1 x */') ENGINE=InnoDB\n PARTITION BY HASH (a) ;");
        let t = HashSet::from(["clientes".to_string()]);
        assert_eq!(strip("UPDATE tienda.clientes SET a = 'tienda.x' WHERE FROM`Tienda` . `clientes`.id", "tienda", &t).unwrap(), "UPDATE  clientes SET a = 'tienda.x' WHERE FROM `clientes`.id");
        assert_eq!(strip("SELECT tienda.id FROM tienda", "tienda", &HashSet::from(["tienda".to_string()])).unwrap(), "SELECT tienda.id FROM tienda");
    }

    #[test]
    fn postgres_rules() {
        all(Postgres, false, &[
            "CREATE EXTENSION dblink", "SELECT dblink_exec('dbname=tienda', 'x')", "SELECT lo_export(1, '/x')", "SELECT \"lo_export\"(1, '/x')", "SELECT pg_catalog . lo_export(1, 'x')", "SELECT query_to_xml('select lo_export(1)', true, true, '')", "COPY t TO PROGRAM 'x'", "COPY t FROM '/x'",
            "CREATE ROLE x", "ALTER ROLE x SUPERUSER", "DROP DATABASE tienda", "ALTER DATABASE tienda RENAME TO x", "ALTER SYSTEM SET a = 1", "CREATE DATABASE x", "CREATE TABLESPACE x LOCATION '/x'", "CREATE TABLE t (a int) TABLESPACE x", "GRANT SELECT ON t TO x", "UPDATE pg_database SET datname = 'x'",
            "WITH x AS (DELETE FROM pg_authid RETURNING 1) SELECT * FROM x", "SET ROLE x", "SELECT set_config('a', 'b', false)", "COMMENT ON DATABASE tienda IS 'x'", "COMMENT ON ROLE x IS 'x'", "CREATE FOREIGN TABLE x (a int) SERVER s", "CREATE SERVER s FOREIGN DATA WRAPPER postgres_fdw", "IMPORT FOREIGN SCHEMA x FROM SERVER s INTO y",
            "CREATE FUNCTION f() RETURNS int LANGUAGE c AS 'x', 'y'", "CREATE FUNCTION f() RETURNS int LANGUAGE plpython3u AS $$ import os $$", "CREATE FUNCTION f(int, text) RETURNS int LANGUAGE internal AS 'lo_export'", "DO $$ BEGIN EXECUTE 'ALTER DATA' || 'BASE tienda RENAME TO x'; END $$",
            "DO $$ BEGIN COPY t TO PROGRAM 'x'; END $$", "DO $$ BEGIN IF true THEN COPY t TO PROGRAM 'x'; END IF; END $$", "DO $$ BEGIN ALTER ROLE x SUPERUSER; END $$", "DO $$ BEGIN PERFORM lo_export(1,'x'); END $$", "DO 'BEGIN PERFORM 1; EXEC'\n'UTE ''x''; END'", "DO E'BEGIN \\x45XECUTE ''x''; END'",
            "DO $$ BEGIN SET session_replication_role = replica; END $$", "CREATE FUNCTION f() RETURNS void LANGUAGE sql AS $$ DROP DATABASE tienda $$", "CREATE FUNCTION f() RETURNS void LANGUAGE sql AS 'COPY t TO PROGRAM ''x'''", "SELECT U&\"lo\\005fexport\"(1, 'x')", "CREATE OPERATOR @@@ (PROCEDURE = lo_export)",
            "CREATE AGGREGATE a (int) (SFUNC = f, STYPE = int)", "CREATE RULE r AS ON INSERT TO t DO INSTEAD NOTHING", "CREATE EVENT TRIGGER t ON ddl_command_end EXECUTE FUNCTION f()", "CREATE PUBLICATION p FOR ALL TABLES", "CREATE SUBSCRIPTION s CONNECTION 'x' PUBLICATION p", "NOTIFY x", "LISTEN x", "VACUUM", "PREPARE x AS SELECT 1", "EXECUTE x",
            "SELECT 1; DROP DATABASE tienda", "SELECT 1 -- x\rDROP DATABASE tienda", "CREATE INDEX CONCURRENTLY i ON t (a)", "ALTER TABLE t OWNER TO x", "REASSIGN OWNED BY a TO b", "DROP OWNED BY a", "CREATE TYPE t (INPUT = a, OUTPUT = b)", "SECURITY LABEL ON TABLE t IS 'x'", "ALTER FUNCTION f() SET role = 'x'", "LOAD 'x'", "EXPLAIN ANALYZE DELETE FROM t",
            "CREATE FUNCTION f() RETURNS int BEGIN ATOMIC SELECT 1; COPY t TO 'x'; END",
        ]);
        all(Postgres, true, &[
            "UPDATE public.clientes SET role = 'admin', nombre = upper(nombre) WHERE id = 1", "INSERT INTO t (a) VALUES ($$it's$$), (E'a\\'b') ON CONFLICT (a) DO UPDATE SET a = excluded.a RETURNING *", "CREATE TYPE e AS ENUM ('a', 'b')", "CREATE TYPE s.e AS ENUM ('a')", "ALTER TYPE e ADD VALUE 'c'",
            "CREATE TABLE t (id serial PRIMARY KEY, u uuid DEFAULT gen_random_uuid(), n numeric(10,2) CHECK (n > 0))", "SELECT nextval('s')", "SELECT * FROM pg_tables", "CREATE SCHEMA ventas", "REFRESH MATERIALIZED VIEW v", "CREATE MATERIALIZED VIEW v AS SELECT 1", "COMMENT ON COLUMN t.a IS 'x'", "TRUNCATE t CASCADE",
            "CREATE TRIGGER t BEFORE INSERT ON a FOR EACH ROW EXECUTE FUNCTION f()", "CREATE CONSTRAINT TRIGGER t AFTER INSERT ON a FOR EACH ROW EXECUTE PROCEDURE f()", "CREATE FUNCTION f(a int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT a * 2 $$", "CREATE FUNCTION f(a int) RETURNS int RETURN a + 1",
            "CREATE OR REPLACE FUNCTION f() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path TO 'public' AS $f$ DECLARE x int := 0; r record; BEGIN <<l>> FOR r IN SELECT * FROM t LOOP x := x + 1; IF x > 3 THEN EXIT l; END IF; END LOOP; NEW.a = x; NEW.b := CASE WHEN x > 1 THEN 2 ELSE 3 END; UPDATE t SET role = 'x'; RAISE NOTICE 'execute %', x; RETURN NEW; EXCEPTION WHEN others THEN RETURN NULL; END $f$",
            "DO $$ BEGIN INSERT INTO t VALUES (1); END $$", "MERGE INTO t USING u ON t.id = u.id WHEN MATCHED THEN DELETE",
        ]);
    }

    #[test]
    fn sqlite_rules() {
        all(Sqlite, false, &["ATTACH 'x.db' AS o", "DETACH o", "VACUUM INTO 'x'", "VACUUM", "PRAGMA writable_schema = 1", "SELECT load_extension('x')", "SELECT 1; ATTACH 'x' AS y", "CREATE VIRTUAL TABLE t USING csv(filename='x')", "CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT 1; END; ATTACH 'x' AS y", "EXPLAIN SELECT 1"]);
        all(Sqlite, true, &["UPDATE t SET a = [b c] || \"d\" || 'it''s'", "CREATE VIRTUAL TABLE t USING fts5(a)", "CREATE TRIGGER t AFTER INSERT ON a BEGIN UPDATE b SET n = CASE WHEN 1 THEN 2 ELSE 3 END; DELETE FROM c; END", "INSERT OR REPLACE INTO t VALUES (1)", "REPLACE INTO t VALUES (1)", "BEGIN IMMEDIATE", "CREATE TABLE t (a, b)", "ALTER TABLE t RENAME COLUMN a TO b", "DROP TABLE t"]);
    }
}
