//! Lectura del catálogo de cada motor.
use crate::{
    db::{Conn, Engine, Res},
    ddl::{ident, lit, qualified},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TableRef {
    pub db: String,
    #[serde(default)]
    pub schema: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Object {
    pub schema: String,
    pub name: String,
    pub view: bool,
    pub rows: Option<i64>,
    pub bytes: Option<i64>,
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Column {
    pub name: String,
    pub ty: String,
    pub nullable: bool,
    /// Expresión SQL, tal como se escribiría tras DEFAULT.
    pub default: Option<String>,
    pub auto: bool,
    pub comment: String,
    pub pk: bool,
    pub generated: bool,
    /// MySQL: intercalación y ON UPDATE, que MODIFY perdería si no se repiten.
    pub collation: String,
    pub on_update: String,
    /// PostgreSQL: tipo sin longitud, para convertir valores sin truncarlos.
    pub base_ty: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Index {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
    /// Respaldado por una restricción (no se borra con DROP INDEX).
    pub constraint: bool,
    /// Definición tal como está escrita, para editarla sin perder prefijos, orden, expresiones, tipo ni WHERE.
    /// Lo de antes de las columnas, cada columna y lo de después. En MySQL solo la rellena `table`.
    pub head: String,
    pub parts: Vec<String>,
    pub tail: String,
    /// Por qué no se puede editar; vacío si se puede.
    pub locked: String,
}

impl Index {
    fn define(&mut self, sql: &str) {
        if self.primary {
            self.locked = "La clave primaria se cambia con la llave de cada columna.".into();
        }
        if !self.locked.is_empty() {
            return;
        }
        match crate::sqlite::split(sql) {
            Ok((head, parts, tail)) if parts.len() == self.columns.len() => (self.head, self.parts, self.tail) = (head, parts, tail),
            _ => self.locked = "No se pudo leer su definición completa: para cambiarlo, elimínalo y créalo de nuevo.".into(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    /// Vacío si es el mismo esquema (o base, en MySQL) que la tabla.
    pub ref_schema: String,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    pub on_delete: String,
    pub on_update: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct TableInfo {
    pub view: bool,
    pub columns: Vec<Column>,
    pub indexes: Vec<Index>,
    pub fks: Vec<ForeignKey>,
    /// Columnas que identifican una fila; vacío = solo lectura.
    pub key: Vec<String>,
    /// Guarda valores largos: conviene pedir solo el principio.
    pub wide: bool,
    pub ddl: String,
}

pub const ROWID: &str = "__rowid__";

fn s(r: &[Option<String>], i: usize) -> String {
    r.get(i).cloned().flatten().unwrap_or_default()
}
fn yes(r: &[Option<String>], i: usize) -> bool {
    matches!(s(r, i).to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "t")
}
fn list(r: &[Option<String>], i: usize) -> Vec<String> {
    serde_json::from_str::<Vec<Option<String>>>(&s(r, i)).unwrap_or_default().into_iter().map(|x| x.unwrap_or_else(|| "(expresión)".into())).collect()
}

pub async fn databases(c: &mut Conn) -> Res<Vec<String>> {
    let q = match c.engine() {
        Engine::Mysql => "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME",
        Engine::Postgres => "SELECT datname FROM pg_database WHERE datallowconn AND NOT datistemplate ORDER BY datname",
        Engine::Sqlite => return Ok(vec!["main".into()]),
    };
    Ok(c.catalog(&[q.into()]).await?[0].iter().map(|r| s(r, 0)).collect())
}

pub async fn version(c: &mut Conn) -> Res<String> {
    let q = match c.engine() {
        Engine::Mysql => "SELECT VERSION()",
        Engine::Postgres => "SHOW server_version",
        Engine::Sqlite => "SELECT sqlite_version()",
    };
    Ok(c.texts(q).await?.first().map(|r| s(r, 0)).unwrap_or_default())
}

pub async fn objects(c: &mut Conn, db: &str) -> Res<Vec<Object>> {
    let q = match c.engine() {
        Engine::Mysql => format!(
            "SELECT '', TABLE_NAME, TABLE_TYPE LIKE '%VIEW%', TABLE_ROWS, DATA_LENGTH + INDEX_LENGTH, COALESCE(ENGINE,'') FROM information_schema.TABLES WHERE TABLE_SCHEMA = {} AND TABLE_TYPE <> 'SEQUENCE' ORDER BY TABLE_NAME",
            lit(Engine::Mysql, db)
        ),
        Engine::Postgres => "SELECT n.nspname, c.relname, c.relkind IN ('v','m'), CASE WHEN c.relkind = 'v' OR c.reltuples < 0 THEN NULL ELSE c.reltuples::bigint END, CASE WHEN c.relkind = 'v' OR c.reltuples < 0 THEN NULL ELSE (SELECT sum(z.relpages::bigint) FROM pg_class z WHERE z.oid = c.oid OR z.oid = c.reltoastrelid OR z.oid IN (SELECT i.indexrelid FROM pg_index i WHERE i.indrelid IN (c.oid, c.reltoastrelid))) * current_setting('block_size')::int END, CASE c.relkind WHEN 'm' THEN 'materializada' WHEN 'p' THEN 'particionada' WHEN 'f' THEN 'externa' ELSE '' END FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r','p','v','m','f') AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema' ORDER BY n.nspname = 'public' DESC, n.nspname, c.relname".into(),
        Engine::Sqlite => "SELECT '', name, type = 'view', NULL, NULL, '' FROM sqlite_master WHERE type IN ('table','view') AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name".into(),
    };
    Ok(c.catalog(&[q])
        .await?[0]
        .iter()
        .map(|r| Object { schema: s(r, 0), name: s(r, 1), view: yes(r, 2), rows: s(r, 3).parse().ok(), bytes: s(r, 4).parse().ok(), note: s(r, 5) })
        .collect())
}

pub async fn columns(c: &mut Conn, t: &TableRef) -> Res<Vec<Column>> {
    Ok(columns_in(c, &t.db, Some(t)).await?.into_iter().map(|x| x.2).collect())
}

/// Tablas del usuario en PostgreSQL; las particiones cuentan como parte de su tabla madre.
const PG_USER_TABLES: &str = "k.relkind IN ('r','p') AND NOT k.relispartition AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'";

/// CHECK escrito dentro de la definición de una columna de MariaDB, con un espacio delante.
pub async fn column_check(c: &mut Conn, t: &TableRef, col: &str) -> Res<Option<String>> {
    let e = Engine::Mysql;
    let sql = c.texts(&format!("SHOW CREATE TABLE {}", qualified(e, t))).await?.first().map(|r| s(r, 1)).unwrap_or_default();
    let head = format!("  {} ", ident(e, col));
    let line = sql.lines().find(|l| l.starts_with(&head)).unwrap_or_default().trim_end_matches(',');
    Ok(line.rfind(" CHECK (").filter(|_| line.ends_with(')')).map(|i| line[i..].to_string()))
}

fn my_scope(db: &str, t: Option<&TableRef>, col: &str) -> String {
    let one = t.map(|t| format!(" AND {col}TABLE_NAME = {}", lit(Engine::Mysql, &t.name))).unwrap_or_default();
    format!("{col}TABLE_SCHEMA = {}{one}", lit(Engine::Mysql, db))
}
fn pg_scope(t: Option<&TableRef>) -> String {
    t.map(|t| format!("k.oid = {}::regclass", lit(Engine::Postgres, &qualified(Engine::Postgres, t)))).unwrap_or_else(|| PG_USER_TABLES.into())
}

/// Columnas de una tabla o de toda la base en una sola consulta: (esquema, tabla, columna).
async fn columns_in(c: &mut Conn, db: &str, t: Option<&TableRef>) -> Res<Vec<(String, String, Column)>> {
    let e = c.engine();
    if e != Engine::Sqlite {
        let maria = c.maria().await?;
        return Ok(columns_of(e, maria, &c.catalog(&[columns_sql(e, db, t)]).await?[0]));
    }
    let t = t.ok_or("Falta la tabla.")?;
    let sql = c.texts(&format!("SELECT sql FROM sqlite_master WHERE name = {}", lit(e, &t.name))).await?;
    let auto = sql.first().is_some_and(|r| crate::sqlite::has_word(&s(r, 0), "AUTOINCREMENT"));
    Ok(c.texts(&format!("SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo({}) WHERE hidden <> 1 ORDER BY cid", lit(e, &t.name)))
        .await?
        .iter()
        .map(|r| {
            let col = Column {
                name: s(r, 0),
                ty: s(r, 1),
                nullable: !yes(r, 2),
                default: r[3].clone(),
                auto: auto && s(r, 4) != "0",
                pk: s(r, 4) != "0",
                generated: matches!(s(r, 5).as_str(), "2" | "3"),
                ..Default::default()
            };
            (String::new(), t.name.clone(), col)
        })
        .collect())
}

fn columns_sql(e: Engine, db: &str, t: Option<&TableRef>) -> String {
    match e {
        Engine::Mysql => format!(
            "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, EXTRA, COLUMN_COMMENT, COLUMN_KEY = 'PRI', COLLATION_NAME, COALESCE(GENERATION_EXPRESSION,'') <> '', TABLE_NAME FROM information_schema.COLUMNS WHERE {} ORDER BY TABLE_NAME, ORDINAL_POSITION",
            my_scope(db, t, "")
        ),
        _ => format!(
            "SELECT a.attname, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, pg_get_expr(d.adbin, d.adrelid), a.attidentity <> '', col_description(a.attrelid, a.attnum), EXISTS(SELECT 1 FROM pg_index i WHERE i.indrelid = a.attrelid AND i.indisprimary AND a.attnum = ANY(i.indkey)), a.attgenerated <> '', format_type(a.atttypid, -1), n.nspname, k.relname FROM pg_attribute a JOIN pg_class k ON k.oid = a.attrelid JOIN pg_namespace n ON n.oid = k.relnamespace LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum WHERE {} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY n.nspname, k.relname, a.attnum",
            pg_scope(t)
        ),
    }
}

fn columns_of(e: Engine, maria: bool, rows: &[Vec<Option<String>>]) -> Vec<(String, String, Column)> {
    match e {
        Engine::Mysql => {
            rows.iter()
                .map(|r| {
                    let extra = s(r, 4);
                    let up = extra.to_ascii_lowercase();
                    let on_update = up.find("on update ").map(|p| extra[p + 10..].trim().to_string()).unwrap_or_default();
                    let default = r[3].clone().map(|d| mysql_default(&d, maria, up.contains("default_generated"))).filter(|d| !(maria && d == "NULL"));
                    let col = Column {
                        name: s(r, 0),
                        ty: s(r, 1),
                        nullable: yes(r, 2),
                        default,
                        auto: up.contains("auto_increment"),
                        comment: s(r, 5),
                        pk: yes(r, 6),
                        generated: yes(r, 8),
                        collation: s(r, 7),
                        on_update,
                        base_ty: String::new(),
                    };
                    (String::new(), s(r, 9), col)
                })
                .collect()
        }
        Engine::Postgres => {
            rows.iter()
                .map(|r| {
                    let col = Column {
                        name: s(r, 0),
                        ty: s(r, 1),
                        nullable: yes(r, 2),
                        default: r[3].clone(),
                        auto: yes(r, 4),
                        comment: s(r, 5),
                        pk: yes(r, 6),
                        generated: yes(r, 7),
                        base_ty: s(r, 8),
                        ..Default::default()
                    };
                    (s(r, 9), s(r, 10), col)
                })
                .collect()
        }
        Engine::Sqlite => vec![],
    }
}

/// MySQL guarda el valor por defecto sin comillas; MariaDB ya lo guarda como expresión.
fn mysql_default(d: &str, maria: bool, expr: bool) -> String {
    let up = d.to_ascii_uppercase();
    if maria || up.starts_with("CURRENT_TIMESTAMP") || up.starts_with("B'") {
        d.into()
    } else if expr {
        // information_schema escapa las comillas de las expresiones: (_utf8mb4\'x\')
        format!("({})", d.replace("\\'", "'"))
    } else {
        lit(Engine::Mysql, d)
    }
}

pub async fn indexes(c: &mut Conn, t: &TableRef) -> Res<Vec<Index>> {
    let e = c.engine();
    Ok(indexes_of(e, &c.catalog(&[indexes_sql(e, t)]).await?[0]))
}

fn indexes_sql(e: Engine, t: &TableRef) -> String {
    match e {
        Engine::Mysql => format!(
            "SELECT INDEX_NAME, COLUMN_NAME, NON_UNIQUE = 0 FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {} ORDER BY INDEX_NAME = 'PRIMARY' DESC, INDEX_NAME, SEQ_IN_INDEX",
            lit(e, &t.db),
            lit(e, &t.name)
        ),
        Engine::Postgres => format!(
            "SELECT c.relname, (SELECT json_agg(a.attname ORDER BY k.o) FROM unnest(i.indkey::int2[]) WITH ORDINALITY k(n, o) LEFT JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.n WHERE k.o <= i.indnkeyatts), i.indisunique, i.indisprimary, EXISTS(SELECT 1 FROM pg_constraint x WHERE x.conindid = i.indexrelid AND x.contype IN ('p','u','x')), COALESCE((SELECT pg_get_constraintdef(x.oid) FROM pg_constraint x WHERE x.conindid = i.indexrelid AND x.contype = 'u'), pg_get_indexdef(i.indexrelid)), CASE WHEN i.indisexclusion THEN 'Es una restricción EXCLUDE: para cambiarla, elimínala y créala de nuevo.' WHEN c.reltablespace <> 0 THEN 'Está en otro tablespace y al rehacerlo cambiaría de sitio.' WHEN i.indisclustered THEN 'La tabla está ordenada por él (CLUSTER) y al rehacerlo se perdería.' WHEN i.indisreplident THEN 'La replicación lo usa para identificar las filas.' ELSE '' END FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE i.indrelid = {}::regclass ORDER BY i.indisprimary DESC, c.relname",
            lit(e, &qualified(e, t))
        ),
        Engine::Sqlite => format!(
            "SELECT l.name, (SELECT json_group_array(name) FROM (SELECT name FROM pragma_index_info(l.name) ORDER BY seqno)), l.\"unique\", l.origin = 'pk', l.origin <> 'c', (SELECT sql FROM sqlite_master WHERE type = 'index' AND name = l.name), CASE WHEN l.origin = 'u' THEN 'Es una restricción UNIQUE escrita en la tabla: SQLite no la cambia por separado.' ELSE '' END FROM pragma_index_list({}) l ORDER BY l.origin = 'pk' DESC, l.name",
            lit(e, &t.name)
        ),
    }
}

fn indexes_of(e: Engine, rows: &[Vec<Option<String>>]) -> Vec<Index> {
    if e != Engine::Mysql {
        return rows
            .iter()
            .map(|r| {
                let mut i = Index { name: s(r, 0), columns: list(r, 1), unique: yes(r, 2), primary: yes(r, 3), constraint: yes(r, 4), locked: s(r, 6), ..Default::default() };
                i.define(&s(r, 5));
                i
            })
            .collect();
    }
    // Una fila por columna: JSON_ARRAYAGG no garantiza el orden
    let mut out: Vec<Index> = vec![];
    for r in rows {
        let name = s(r, 0);
        if out.last().map_or(true, |i| i.name != name) {
            out.push(Index { primary: name == "PRIMARY", unique: yes(r, 2), name, ..Default::default() });
        }
        out.last_mut().unwrap().columns.push(r[1].clone().unwrap_or_else(|| "(expresión)".into()));
    }
    out
}

/// Completa los índices de MySQL con su línea de SHOW CREATE TABLE: el catálogo no lo cuenta todo.
fn mysql_defs(idx: &mut [Index], create: &str) {
    for i in idx {
        let key = format!("KEY {} ", ident(Engine::Mysql, &i.name));
        let line = create.lines().map(|l| l.trim().trim_end_matches(',')).find(|l| ["", "UNIQUE ", "FULLTEXT ", "SPATIAL "].iter().any(|k| l.strip_prefix(k).is_some_and(|r| r.starts_with(&key)))).unwrap_or_default();
        i.define(line);
        // En MySQL la barra escapa comillas y el corte por columnas no la entiende
        if i.parts.iter().any(|p| p.contains('\\')) {
            i.locked = "Usa una expresión con textos escapados: para cambiarlo, elimínalo y créalo de nuevo.".into();
        }
    }
}

pub async fn fks(c: &mut Conn, t: &TableRef) -> Res<Vec<ForeignKey>> {
    Ok(fks_in(c, &t.db, Some(t)).await?.into_iter().map(|x| x.2).collect())
}

async fn fks_in(c: &mut Conn, db: &str, t: Option<&TableRef>) -> Res<Vec<(String, String, ForeignKey)>> {
    let e = c.engine();
    Ok(fks_of(&c.catalog(&[fks_sql(e, db, t)?]).await?[0]))
}

fn fks_sql(e: Engine, db: &str, t: Option<&TableRef>) -> Res<String> {
    Ok(match e {
        Engine::Mysql => format!(
                "SELECT k.CONSTRAINT_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME, r.DELETE_RULE, r.UPDATE_RULE, IF(k.REFERENCED_TABLE_SCHEMA = k.TABLE_SCHEMA, '', k.REFERENCED_TABLE_SCHEMA), '', k.TABLE_NAME FROM information_schema.KEY_COLUMN_USAGE k JOIN information_schema.REFERENTIAL_CONSTRAINTS r ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND r.TABLE_NAME = k.TABLE_NAME WHERE {} AND k.REFERENCED_TABLE_NAME IS NOT NULL ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION",
                my_scope(db, t, "k.")
            ),
        Engine::Postgres => format!(
                "SELECT x.conname, a.attname, f.relname, b.attname, {r}, {u}, CASE WHEN f.relnamespace = k.relnamespace THEN '' ELSE (SELECT y.nspname::text FROM pg_namespace y WHERE y.oid = f.relnamespace) END, n.nspname, k.relname FROM pg_constraint x JOIN pg_class k ON k.oid = x.conrelid JOIN pg_namespace n ON n.oid = k.relnamespace JOIN pg_class f ON f.oid = x.confrelid CROSS JOIN LATERAL unnest(x.conkey, x.confkey) WITH ORDINALITY j(l, r, o) JOIN pg_attribute a ON a.attrelid = x.conrelid AND a.attnum = j.l JOIN pg_attribute b ON b.attrelid = x.confrelid AND b.attnum = j.r WHERE x.contype = 'f' AND {w} ORDER BY n.nspname, k.relname, x.conname, j.o",
                r = pg_rule("x.confdeltype"),
                u = pg_rule("x.confupdtype"),
                w = pg_scope(t)
            ),
        Engine::Sqlite => {
            let n = lit(Engine::Sqlite, &t.ok_or("Falta la tabla.")?.name);
            format!("SELECT 'fk_' || id, \"from\", \"table\", COALESCE(\"to\", (SELECT name FROM pragma_table_info(\"table\") WHERE pk = seq + 1)), on_delete, on_update, '', '', {n} FROM pragma_foreign_key_list({n}) ORDER BY id, seq")
        }
    })
}

fn fks_of(rows: &[Vec<Option<String>>]) -> Vec<(String, String, ForeignKey)> {
    let mut out: Vec<(String, String, ForeignKey)> = vec![];
    for r in rows {
        let (name, sch, tab) = (s(r, 0), s(r, 7), s(r, 8));
        if out.last().map_or(true, |f| f.2.name != name || f.0 != sch || f.1 != tab) {
            out.push((sch, tab, ForeignKey { name, columns: vec![], ref_schema: s(r, 6), ref_table: s(r, 2), ref_columns: vec![], on_delete: s(r, 4), on_update: s(r, 5) }));
        }
        let f = &mut out.last_mut().unwrap().2;
        f.columns.push(s(r, 1));
        f.ref_columns.push(s(r, 3));
    }
    out
}

#[derive(Clone, Debug, Serialize)]
pub struct Table {
    pub schema: String,
    pub name: String,
    pub columns: Vec<Column>,
    pub fks: Vec<ForeignKey>,
}

/// Columnas de todas las tablas de la base, en un viaje: clave (esquema, tabla).
pub async fn all_columns(c: &mut Conn, db: &str) -> Res<std::collections::HashMap<(String, String), Vec<Column>>> {
    let mut out = std::collections::HashMap::<_, Vec<_>>::new();
    for (s, n, x) in columns_in(c, db, None).await? {
        out.entry((s, n)).or_default().push(x);
    }
    Ok(out)
}

/// Todas las tablas con columnas y relaciones, para el diagrama y la comparación.
pub async fn tables(c: &mut Conn, db: &str) -> Res<Vec<Table>> {
    let names: Vec<_> = objects(c, db).await?.into_iter().filter(|o| !o.view).map(|o| (o.schema, o.name)).collect();
    let (mut cols, mut fk) = (vec![], vec![]);
    if c.engine() == Engine::Sqlite {
        for (_, n) in &names {
            let t = TableRef { db: db.into(), name: n.clone(), ..Default::default() };
            cols.extend(columns_in(c, db, Some(&t)).await?);
            fk.extend(fks_in(c, db, Some(&t)).await?);
        }
    } else {
        cols = columns_in(c, db, None).await?;
        fk = fks_in(c, db, None).await?;
    }
    let mut out: Vec<Table> = names.into_iter().map(|(schema, name)| Table { schema, name, columns: vec![], fks: vec![] }).collect();
    let pos: std::collections::HashMap<_, _> = out.iter().enumerate().map(|(i, t)| ((t.schema.clone(), t.name.clone()), i)).collect();
    for (s, n, x) in cols {
        if let Some(&i) = pos.get(&(s, n)) {
            out[i].columns.push(x);
        }
    }
    for (s, n, x) in fk {
        if let Some(&i) = pos.get(&(s, n)) {
            out[i].fks.push(x);
        }
    }
    out.retain(|t| !t.columns.is_empty());
    Ok(out)
}

fn pg_rule(col: &str) -> String {
    format!("CASE {col} WHEN 'a' THEN 'NO ACTION' WHEN 'r' THEN 'RESTRICT' WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' ELSE 'SET DEFAULT' END")
}

fn view_sql(e: Engine, t: &TableRef) -> String {
    match e {
        Engine::Mysql => format!("SELECT TABLE_TYPE LIKE '%VIEW%' FROM information_schema.TABLES WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {}", lit(e, &t.db), lit(e, &t.name)),
        Engine::Postgres => format!("SELECT relkind IN ('v','m') FROM pg_class WHERE oid = {}::regclass", lit(e, &qualified(e, t))),
        Engine::Sqlite => format!("SELECT type = 'view' FROM sqlite_master WHERE type IN ('table','view') AND name = {}", lit(e, &t.name)),
    }
}

pub async fn table(c: &mut Conn, t: &TableRef) -> Res<TableInfo> {
    let e = c.engine();
    let gone = || format!("«{}» ya no existe.", t.name);
    if e != Engine::Sqlite {
        // Todo en un viaje: con un servidor lejano cada consulta suelta se nota
        let maria = c.maria().await?;
        let mut qs = vec![view_sql(e, t), columns_sql(e, &t.db, Some(t)), indexes_sql(e, t), fks_sql(e, &t.db, Some(t))?];
        if e == Engine::Mysql {
            qs.push(format!("SHOW CREATE TABLE {}", qualified(e, t))); // sirve también para las vistas
            qs.push(format!("SELECT AVG_ROW_LENGTH > 4000 FROM information_schema.TABLES WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {}", lit(e, &t.db), lit(e, &t.name)));
        } else {
            qs.push(format!("SELECT relkind = 'm', pg_get_viewdef(oid, true) FROM pg_class WHERE oid = {}::regclass AND relkind IN ('v','m')", lit(e, &qualified(e, t))));
            qs.push(format!("SELECT relkind = 'v' OR (reltoastrelid <> 0 AND pg_relation_size(reltoastrelid) > 0) FROM pg_class WHERE oid = {}::regclass", lit(e, &qualified(e, t))));
            qs.extend(pg_catalog_sql(Some(t)));
        }
        let mut r = c.catalog(&qs).await.map_err(|m| if m.contains("[42S02]") || m.contains("[42P01]") || m.contains("[3F000]") { gone() } else { m })?;
        let view = r[0].first().map(|r| yes(r, 0)).ok_or_else(gone)?;
        let columns: Vec<_> = columns_of(e, maria, &r[1]).into_iter().map(|x| x.2).collect();
        let (mut indexes, fks) = if view { (vec![], vec![]) } else { (indexes_of(e, &r[2]), fks_of(&r[3]).into_iter().map(|x| x.2).collect()) };
        let ddl = if e == Engine::Mysql {
            let create = r[4].first().map(|r| s(r, 1)).unwrap_or_default();
            mysql_defs(&mut indexes, &create);
            create + ";"
        } else if let Some(v) = r[4].first() {
            format!("CREATE {}VIEW {} AS\n{}", if yes(v, 0) { "MATERIALIZED " } else { "" }, qualified(e, t), s(v, 1))
        } else {
            let p = pg_parts_of(&PgCatalog::of(r.split_off(6)), t, &columns);
            [p.create, p.fks.into_iter().map(|f| f.2).collect()].concat().join("\n\n")
        };
        let key = if view { vec![] } else { key_of(e, &columns, &indexes) };
        let wide = r[5].first().is_some_and(|r| yes(r, 0)) || view;
        return Ok(TableInfo { view, columns, indexes, fks, key, wide, ddl });
    }
    let view = c.texts(&view_sql(e, t)).await?.first().map(|r| yes(r, 0)).ok_or_else(gone)?;
    let columns = columns(c, t).await?;
    let indexes = if view { vec![] } else { indexes(c, t).await? };
    let fks = if view { vec![] } else { fks(c, t).await? };
    let key = if view { vec![] } else { row_key(c, t, &columns, &indexes).await? };
    let ddl = ddl(c, t, view, &columns).await?;
    Ok(TableInfo { view, columns, indexes, fks, key, wide: false, ddl })
}

async fn row_key(c: &mut Conn, t: &TableRef, cols: &[Column], idx: &[Index]) -> Res<Vec<String>> {
    // En SQLite el rowid sirve siempre que no choque con WITHOUT ROWID
    if c.engine() == Engine::Sqlite && c.texts(&format!("SELECT rowid FROM {} LIMIT 0", qualified(Engine::Sqlite, t))).await.is_ok() {
        return Ok(vec![ROWID.into()]);
    }
    Ok(key_of(c.engine(), cols, idx))
}

pub fn key_of(e: Engine, cols: &[Column], idx: &[Index]) -> Vec<String> {
    let pk: Vec<_> = cols.iter().filter(|c| c.pk).map(|c| c.name.clone()).collect();
    if !pk.is_empty() {
        return pk;
    }
    let solid = |n: &String| cols.iter().any(|c| c.name == *n && !c.nullable);
    // Un índice único parcial no identifica filas; solo valen los respaldados por restricción en PostgreSQL
    let pg = e == Engine::Postgres;
    idx.iter().find(|i| i.unique && (!pg || i.constraint) && i.columns.iter().all(solid)).map(|i| i.columns.clone()).unwrap_or_default()
}

pub async fn ddl(c: &mut Conn, t: &TableRef, view: bool, cols: &[Column]) -> Res<String> {
    let e = c.engine();
    Ok(match e {
        Engine::Mysql => {
            let r = c.texts(&format!("SHOW CREATE {} {}", if view { "VIEW" } else { "TABLE" }, qualified(e, t))).await?;
            r.first().map(|r| s(r, 1)).unwrap_or_default() + ";"
        }
        Engine::Sqlite => {
            let r = c
                .texts(&format!("SELECT sql FROM sqlite_master WHERE tbl_name = {} AND sql IS NOT NULL ORDER BY type IN ('table','view') DESC, rowid", lit(e, &t.name)))
                .await?;
            r.iter().map(|r| s(r, 0) + ";").collect::<Vec<_>>().join("\n\n")
        }
        Engine::Postgres => {
            let q = qualified(e, t);
            let reg = format!("{}::regclass", lit(e, &q));
            if view {
                let r = c.texts(&format!("SELECT relkind = 'm', pg_get_viewdef(oid, true) FROM pg_class WHERE oid = {reg}")).await?;
                let r = r.first().ok_or("La vista ya no existe.")?;
                return Ok(format!("CREATE {}VIEW {q} AS\n{}", if yes(r, 0) { "MATERIALIZED " } else { "" }, s(r, 1)));
            }
            let (body, fks) = pg_table_parts(c, t, cols).await?;
            [vec![body], fks].concat().join("\n\n")
        }
    })
}

/// CREATE TABLE con sus índices y, aparte, las claves foráneas (en un volcado van al final).
pub async fn pg_table_parts(c: &mut Conn, t: &TableRef, cols: &[Column]) -> Res<(String, Vec<String>)> {
    let p = pg_parts(c, t, cols).await?;
    Ok((p.create.join("\n\n"), p.fks.iter().map(|f| f.2.clone()).collect()))
}

/// Piezas de una tabla de PostgreSQL. Cada pareja es (nombre, definición) y, en su caso, la sentencia que la crea.
pub struct PgParts {
    /// (columna, definición)
    pub cols: Vec<(String, String)>,
    pub create: Vec<String>,
    pub constraints: Vec<(String, String, String)>,
    pub indexes: Vec<(String, String, String)>,
    pub fks: Vec<(String, String, String)>,
    /// Secuencias de columnas serial: (secuencia, columna).
    pub owned: Vec<(String, String)>,
}

/// Catálogo de una tabla de PostgreSQL, o de todas en una sola lectura. Cada fila empieza por (esquema, tabla).
pub struct PgCatalog {
    identity: Vec<Vec<Option<String>>>,
    constraints: Vec<Vec<Option<String>>>,
    indexes: Vec<Vec<Option<String>>>,
    owned: Vec<Vec<Option<String>>>,
}

impl PgCatalog {
    fn of(r: Vec<Vec<Vec<Option<String>>>>) -> PgCatalog {
        let mut r = r.into_iter();
        let mut next = || r.next().unwrap_or_default();
        PgCatalog { identity: next(), constraints: next(), indexes: next(), owned: next() }
    }
}

pub async fn pg_catalog(c: &mut Conn, t: Option<&TableRef>) -> Res<PgCatalog> {
    Ok(PgCatalog::of(c.catalog(&pg_catalog_sql(t)).await?))
}

/// En el orden de los campos de `PgCatalog`.
fn pg_catalog_sql(t: Option<&TableRef>) -> [String; 4] {
    let on = pg_scope(t);
    let from = "pg_class k JOIN pg_namespace n ON n.oid = k.relnamespace";
    [
        format!("SELECT n.nspname, k.relname, a.attname, a.attidentity FROM {from} JOIN pg_attribute a ON a.attrelid = k.oid WHERE {on} AND a.attidentity <> ''"),
        // contype 'n' (NOT NULL con nombre, PostgreSQL 18) ya va en la columna
        format!("SELECT n.nspname, k.relname, x.conname, x.contype, pg_get_constraintdef(x.oid, true) FROM {from} JOIN pg_constraint x ON x.conrelid = k.oid WHERE {on} AND x.contype IN ('p','u','c','x','f') ORDER BY x.contype = 'p' DESC, x.conname"),
        format!("SELECT n.nspname, k.relname, j.relname, pg_get_indexdef(i.indexrelid) FROM {from} JOIN pg_index i ON i.indrelid = k.oid JOIN pg_class j ON j.oid = i.indexrelid WHERE {on} AND NOT EXISTS(SELECT 1 FROM pg_constraint x WHERE x.conindid = i.indexrelid AND x.contype IN ('p','u','x')) ORDER BY 3"),
        format!("SELECT n.nspname, k.relname, d.objid::regclass::text, a.attname FROM {from} JOIN pg_depend d ON d.refobjid = k.oid AND d.deptype = 'a' AND d.classid = 'pg_class'::regclass JOIN pg_class s ON s.oid = d.objid AND s.relkind = 'S' JOIN pg_attribute a ON a.attrelid = k.oid AND a.attnum = d.refobjsubid WHERE {on}"),
    ]
}

pub async fn pg_parts(c: &mut Conn, t: &TableRef, cols: &[Column]) -> Res<PgParts> {
    Ok(pg_parts_of(&pg_catalog(c, Some(t)).await?, t, cols))
}

pub fn pg_parts_of(cat: &PgCatalog, t: &TableRef, cols: &[Column]) -> PgParts {
    let e = Engine::Postgres;
    let q = qualified(e, t);
    // Las filas de esta tabla, ya sin (esquema, tabla)
    let of = |l: &'_ [Vec<Option<String>>]| l.iter().filter(|r| r[0].as_deref() == Some(&t.schema) && r[1].as_deref() == Some(&t.name)).map(|r| r[2..].to_vec()).collect::<Vec<_>>();
    let gen = of(&cat.identity);
    let defs: Vec<(String, String)> = cols
        .iter()
        .map(|x| {
            let mut l = format!("{} {}", ident(e, &x.name), x.ty);
            if x.auto {
                let always = gen.iter().any(|g| s(g, 0) == x.name && s(g, 1) == "a");
                l += if always { " GENERATED ALWAYS AS IDENTITY" } else { " GENERATED BY DEFAULT AS IDENTITY" };
            } else if let Some(d) = &x.default {
                l += &if x.generated { format!(" GENERATED ALWAYS AS ({d}) STORED") } else { format!(" DEFAULT {d}") };
            }
            if !x.nullable {
                l += " NOT NULL";
            }
            (x.name.clone(), l)
        })
        .collect();
    let mut lines: Vec<String> = defs.iter().map(|d| format!("  {}", d.1)).collect();
    let (mut fks, mut constraints) = (vec![], vec![]);
    for r in of(&cat.constraints) {
        let def = format!("CONSTRAINT {} {}", ident(e, &s(&r, 0)), s(&r, 2));
        let add = format!("ALTER TABLE {q} ADD {def};");
        if s(&r, 1) == "f" {
            fks.push((s(&r, 0), s(&r, 2), add));
        } else {
            lines.push(format!("  {def}"));
            constraints.push((s(&r, 0), s(&r, 2), add));
        }
    }
    let mut create = vec![format!("CREATE TABLE {q} (\n{}\n);", lines.join(",\n"))];
    let indexes: Vec<_> = of(&cat.indexes).iter().map(|r| (s(r, 0), s(r, 1), s(r, 1) + ";")).collect();
    create.extend(indexes.iter().map(|i| i.2.clone()));
    for x in cols.iter().filter(|x| !x.comment.is_empty()) {
        create.push(format!("COMMENT ON COLUMN {q}.{} IS {};", ident(e, &x.name), lit(e, &x.comment)));
    }
    let owned = of(&cat.owned).iter().map(|r| (s(r, 0), s(r, 1))).collect();
    PgParts { cols: defs, create, constraints, indexes, fks, owned }
}

/// Ajusta las secuencias al mayor valor de su columna.
pub async fn pg_setvals(c: &mut Conn, q: &str) -> Res<Vec<String>> {
    pg_all_setvals(c, &[q.into()]).await
}

pub async fn pg_all_setvals(c: &mut Conn, tables: &[String]) -> Res<Vec<String>> {
    let e = Engine::Postgres;
    let ask: Vec<_> = tables
        .iter()
        .map(|q| format!("SELECT a.attname, {0} FROM pg_attribute a WHERE a.attrelid = {0}::regclass AND a.attnum > 0 AND NOT a.attisdropped AND pg_get_serial_sequence({0}, a.attname) IS NOT NULL", lit(e, q)))
        .collect();
    let cols = c.many(&ask).await?.concat();
    Ok(cols
        .iter()
        .map(|r| {
            let (col, q) = (s(r, 0), s(r, 1));
            format!("SELECT setval(pg_get_serial_sequence({}, {}), COALESCE((SELECT MAX({}) FROM {q}), 0) + 1, false);", lit(e, &q), lit(e, &col), ident(e, &col))
        })
        .collect())
}

pub async fn sqlite_sql(c: &mut Conn, t: &str) -> Res<Vec<(String, String)>> {
    let q = format!("SELECT type, sql FROM sqlite_master WHERE tbl_name = {} AND sql IS NOT NULL ORDER BY type = 'table' DESC, rowid", lit(Engine::Sqlite, t));
    Ok(c.texts(&q).await?.iter().map(|r| (s(r, 0), s(r, 1))).collect())
}

/// SHOW CREATE VIEW sin DEFINER: ese usuario puede no existir en el servidor de destino.
pub fn mysql_view(mut s: String) -> String {
    if let (Some(a), Some(b)) = (s.find("DEFINER="), s.find(" SQL SECURITY")) {
        if a < b {
            s.replace_range(a..b + 1, "");
        }
    }
    s.replacen("CREATE ", "CREATE OR REPLACE ", 1)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Trigger {
    pub schema: String,
    pub table: String,
    pub name: String,
    /// Sentencias que lo crean; en PostgreSQL, primero su función.
    pub create: Vec<String>,
}

pub async fn triggers(c: &mut Conn) -> Res<Vec<Trigger>> {
    let mut out = vec![];
    match c.engine() {
        Engine::Mysql => {
            let names = c.texts("SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() ORDER BY EVENT_OBJECT_TABLE, ACTION_TIMING, EVENT_MANIPULATION, ACTION_ORDER").await?;
            let qs: Vec<_> = names.iter().map(|r| format!("SHOW CREATE TRIGGER {}", ident(Engine::Mysql, &s(r, 0)))).collect();
            for (r, sql) in names.iter().zip(c.many(&qs).await?) {
                let (name, table) = (s(r, 0), s(r, 1));
                let r = sql;
                let mut sql = r.first().and_then(|r| r[2].clone()).ok_or_else(|| format!("Sin permiso para leer el trigger {name}."))?;
                if let (Some(a), Some(b)) = (sql.find("DEFINER="), sql.find(" TRIGGER ")) {
                    if a < b {
                        sql.replace_range(a..b + 1, "");
                    }
                }
                out.push(Trigger { schema: String::new(), table, name, create: vec![sql] });
            }
        }
        Engine::Postgres => {
            for r in c.texts("SELECT n.nspname, k.relname, t.tgname, pg_get_functiondef(t.tgfoid), pg_get_triggerdef(t.oid) FROM pg_trigger t JOIN pg_class k ON k.oid = t.tgrelid JOIN pg_namespace n ON n.oid = k.relnamespace JOIN pg_proc p ON p.oid = t.tgfoid JOIN pg_language l ON l.oid = p.prolang WHERE NOT t.tgisinternal AND l.lanname NOT IN ('c','internal') ORDER BY t.oid").await? {
                out.push(Trigger { schema: s(&r, 0), table: s(&r, 1), name: s(&r, 2), create: vec![s(&r, 3).trim_end().to_string(), s(&r, 4)] });
            }
        }
        Engine::Sqlite => {
            for r in c.texts("SELECT tbl_name, name, sql FROM sqlite_master WHERE type = 'trigger' ORDER BY rowid").await? {
                out.push(Trigger { schema: String::new(), table: s(&r, 0), name: s(&r, 1), create: vec![s(&r, 2)] });
            }
        }
    }
    Ok(out)
}
