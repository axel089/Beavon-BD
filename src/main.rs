#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
/// Ejecuta `$body` con la conexión `$c` del hueco `$key`.
/// Una lectura que falla porque se cortó la conexión se repite una vez, ya con otra.
macro_rules! again {
    ($e:expr) => {
        match $e {
            Err(m) if $crate::db::lost(&m) => $e,
            r => r,
        }
    };
}

macro_rules! with {
    ($app:expr, $id:expr, $db:expr, $key:expr, |$c:ident| $body:expr) => {{
        let ses = $app.session(&$id).await?;
        let slot = ses.slot(&$key).await;
        let mut g = ses.ready(&slot, &$db).await?;
        let $c: &mut $crate::db::Conn = &mut g.as_mut().unwrap().0;
        $body
    }};
}

/// Abre a la vez las dos bases en conexiones propias de la pestaña y ejecuta `$body`.
macro_rules! both {
    ($app:expr, $tab:expr, $a:expr, $b:expr, |$x:ident, $y:ident| $body:expr) => {{
        let (sa, sb) = ($app.session(&$a.id).await?, $app.session(&$b.id).await?);
        let (la, lb) = (sa.slot(&format!("{}:a:{}", $tab, $a.db)).await, sb.slot(&format!("{}:b:{}", $tab, $b.db)).await);
        let mut ga = sa.ready(&la, &$a.db).await?;
        let mut gb = sb.ready(&lb, &$b.db).await?;
        let $x = $crate::compare::Side { db: &$a.db, c: &mut ga.as_mut().unwrap().0 };
        let $y = $crate::compare::Side { db: &$b.db, c: &mut gb.as_mut().unwrap().0 };
        $body
    }};
}

mod advice;
mod ai;
mod compare;
mod compat;
mod complete;
mod db;
mod ddl;
#[allow(dead_code)]
mod dialect;
mod edits;
mod explain;
mod guard;
mod hunt;
mod import;
mod io;
mod isar;
mod jobs;
mod mixed;
mod output;
mod program;
mod providers;
mod project;
mod results;
mod routines;
mod sandbox;
mod schema;
mod server;
mod simulate;
mod split;
mod sqlite;
mod store;
mod transfer;
mod translate;
mod tunnel;
mod users;
mod weight;
mod window;
mod zip;
mod versions;
#[cfg(test)]
mod net_tests;
#[cfg(test)]
mod carga;
#[cfg(test)]
mod old_tests;
#[cfg(test)]
mod tests;

use db::{Config, Conn, Engine, Res, ResultSet, Session};
use schema::{Object, TableInfo, TableRef};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};
use tauri::{Manager, State};
use tokio::sync::Mutex;

/// Filas que se guardan por sentencia en el editor SQL.
const ROW_CAP: usize = 5000;

struct App {
    file: PathBuf,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// Serializa las escrituras del archivo de conexiones.
    saving: Mutex<()>,
    jobs: jobs::Jobs,
    /// Ventanas que usan cada conexión abierta, y con qué datos se abrió.
    used: std::sync::Mutex<HashMap<String, (serde_json::Value, HashSet<String>)>>,
    /// Con qué nombre conoce la barra de tareas a la app; vacío en las pruebas y en las copias con carpeta propia.
    bar: Option<String>,
}

type S<'a> = State<'a, App>;

impl App {
    async fn session(&self, id: &str) -> Res<Arc<Session>> {
        self.sessions.lock().await.get(id).cloned().ok_or_else(|| "La conexión está cerrada.".into())
    }

    /// Lo mismo, para una orden que escribe.
    async fn writable(&self, id: &str) -> Res<Arc<Session>> {
        let s = self.session(id).await?;
        s.writable()?;
        Ok(s)
    }

    /// La ventana deja la conexión `id`, o todas. La que ya nadie usa se cierra.
    async fn leave(&self, win: &str, id: Option<&str>) {
        let gone: Vec<String> = {
            let mut used = self.used.lock().unwrap();
            for (k, u) in used.iter_mut() {
                if id.map_or(true, |id| id == k) {
                    u.1.remove(win);
                }
            }
            let gone = used.iter().filter(|(_, u)| u.1.is_empty()).map(|(k, _)| k.clone()).collect::<Vec<_>>();
            used.retain(|_, u| !u.1.is_empty());
            gone
        };
        let mut open = self.sessions.lock().await;
        for k in gone {
            open.remove(&k);
        }
    }

    /// Si otra ventana tiene abierta la conexión.
    fn elsewhere(&self, win: &str, id: &str) -> bool {
        self.used.lock().unwrap().get(id).is_some_and(|u| u.1.iter().any(|l| l != win))
    }

    /// Huellas aceptadas de los servidores SSH.
    fn hosts(&self) -> PathBuf {
        self.file.with_file_name("ssh-hosts.json")
    }

    /// Completa la configuración con sus secretos, los escritos ahora o los guardados. Devuelve la contraseña de la base.
    fn unlock(&self, config: &mut Config, password: Option<String>, ssh_secret: Option<String>) -> Res<String> {
        let saved = |given: Option<String>, id: &str| match given {
            Some(p) => Ok(p),
            None if config.id.is_empty() || config.engine == Engine::Sqlite => Ok(String::new()),
            None => store::password(id).map(Option::unwrap_or_default),
        };
        let p = saved(password, &config.id)?;
        let secret = if config.ssh.is_some() { saved(ssh_secret, &ssh_id(&config.id))? } else { String::new() };
        if let Some(s) = &mut config.ssh {
            s.secret = secret;
            s.hosts = self.hosts();
        }
        Ok(p)
    }
}

/// Lo que decide a qué servidor se entra y cómo: el nombre o la marca no cuentan.
fn target(c: &Config) -> serde_json::Value {
    let mut v = serde_json::to_value(c).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        for k in ["name", "env", "read_only", "save_password"] {
            o.remove(k);
        }
    }
    v
}

/// Entrada del almacén de credenciales con la contraseña SSH o la frase de la clave.
fn ssh_id(id: &str) -> String {
    format!("{id}:ssh")
}

fn meta(db: &str) -> String {
    format!("meta:{db}")
}

#[tauri::command]
fn connections(app: S) -> Res<Vec<Config>> {
    store::load(&app.file)
}

#[tauri::command]
async fn save_connection(app: S<'_>, mut config: Config, password: Option<String>, ssh_secret: Option<String>) -> Res<Config> {
    let _g = app.saving.lock().await;
    let mut all = store::load(&app.file)?;
    if config.id.is_empty() {
        config.id = uuid::Uuid::new_v4().to_string();
    }
    config.read_only |= config.isar;
    if !config.save_password {
        store::set_password(&config.id, None)?;
    } else if let Some(p) = &password {
        store::set_password(&config.id, Some(p))?;
    }
    if !config.save_password || config.ssh.is_none() {
        store::set_password(&ssh_id(&config.id), None)?;
    } else if let Some(p) = &ssh_secret {
        store::set_password(&ssh_id(&config.id), Some(p))?;
    }
    match all.iter_mut().find(|c| c.id == config.id) {
        Some(c) => *c = config.clone(),
        None => all.push(config.clone()),
    }
    store::save(&app.file, &all)?;
    // La marca y el modo de solo lectura valen desde ya, aunque la conexión esté abierta
    let mut open = app.sessions.lock().await;
    if let Some(s) = open.get(&config.id).and_then(|s| s.marked(&config)) {
        open.insert(config.id.clone(), Arc::new(s));
    }
    Ok(config)
}

#[tauri::command]
async fn delete_connection(app: S<'_>, win: tauri::WebviewWindow, sims: State<'_, simulate::Sims>, id: String) -> Res<()> {
    if app.elsewhere(win.label(), &id) {
        return Err("Está abierta en otra ventana de Beavon. Desconéctala allí antes de quitarla.".into());
    }
    let _ = simulate::sweep(&app, &sims, Some(&id)).await; // después ya no habría con qué borrar sus copias temporales
    let _g = app.saving.lock().await;
    let mut all = store::load(&app.file)?;
    all.retain(|c| c.id != id);
    store::save(&app.file, &all)?;
    app.sessions.lock().await.remove(&id);
    store::set_password(&ssh_id(&id), None)?;
    store::set_password(&id, None)
}

/// Acepta la huella de un servidor SSH que el usuario acaba de ver.
#[tauri::command]
async fn ssh_trust(app: S<'_>, host: String, print: String) -> Res<()> {
    tunnel::trust(&app.hosts(), &host, &print)
}

#[tauri::command]
async fn ssh_forget(app: S<'_>, host: String) -> Res<()> {
    tunnel::forget(&app.hosts(), &host)
}

#[derive(Serialize)]
struct Opened {
    version: String,
    databases: Vec<String>,
}

#[tauri::command]
async fn test_connection(app: S<'_>, mut config: Config, password: Option<String>, ssh_secret: Option<String>) -> Res<String> {
    if config.isar {
        return isar::check(&config.database);
    }
    let p = app.unlock(&mut config, password, ssh_secret)?;
    let mut c = Conn::open(&config, &p, "").await?;
    schema::version(&mut c).await
}

#[tauri::command]
async fn connect(app: S<'_>, win: tauri::WebviewWindow, sims: State<'_, simulate::Sims>, id: String, password: Option<String>, ssh_secret: Option<String>, sure: Option<bool>) -> Res<Opened> {
    let mut config = store::load(&app.file)?.into_iter().find(|c| c.id == id).ok_or("Esa conexión ya no existe.")?;
    let to = target(&config);
    // Ya abierta en otra ventana: se comparte. Abrirla de nuevo cortaría lo que tenga a medias, como una transacción
    let same = sure != Some(true) && app.used.lock().unwrap().get(&id).is_some_and(|u| u.0 == to);
    let open = if same { app.session(&id).await.ok() } else { None };
    let ses = match open {
        Some(s) => s,
        None => {
            let p = app.unlock(&mut config, password, ssh_secret)?;
            Arc::new(isar::session(config, p, &app.file, sure == Some(true)).await?)
        }
    };
    let slot = ses.slot(&meta("")).await;
    let r = {
        let mut g = ses.ready(&slot, "").await?;
        let c = &mut g.as_mut().unwrap().0;
        Opened { version: if ses.cfg.isar { isar::VERSION.into() } else { schema::version(c).await? }, databases: schema::databases(c).await? }
    };
    app.sessions.lock().await.insert(id.clone(), ses);
    {
        let mut used = app.used.lock().unwrap();
        let u = used.entry(id.clone()).or_default();
        u.0 = to;
        u.1.insert(win.label().into());
    }
    let _ = simulate::sweep(&app, &sims, Some(&id)).await; // si falla, se reintenta en la próxima conexión
    Ok(r)
}

#[tauri::command]
async fn disconnect(app: S<'_>, win: tauri::WebviewWindow, id: String) -> Res<()> {
    app.leave(win.label(), Some(&id)).await;
    Ok(())
}

/// Si la conexión ya está abierta en alguna ventana: entonces no hace falta su contraseña.
#[tauri::command]
fn is_open(app: S, id: String) -> bool {
    app.used.lock().unwrap().contains_key(&id)
}

#[tauri::command]
fn create_sqlite(path: PathBuf) -> Res<()> {
    // Un archivo vacío es una base SQLite válida; create_new evita pisar uno existente
    std::fs::File::options().write(true).create_new(true).open(path).map(|_| ()).map_err(|e| format!("No se pudo crear el archivo: {e}"))
}

#[tauri::command]
async fn databases(app: S<'_>, id: String) -> Res<Vec<String>> {
    again!(with!(app, id, "", meta(""), |c| schema::databases(c).await))
}

#[tauri::command]
async fn objects(app: S<'_>, id: String, db: String) -> Res<Vec<Object>> {
    again!(with!(app, id, db, meta(&db), |c| schema::objects(c, &db).await))
}

#[tauri::command]
async fn table_info(app: S<'_>, id: String, table: TableRef) -> Res<TableInfo> {
    again!(with!(app, id, table.db, meta(&table.db), |c| schema::table(c, &table).await))
}

#[tauri::command]
async fn browse(app: S<'_>, id: String, tab: String, table: TableRef, cols: Vec<schema::Column>, key: Vec<String>, view: ddl::Browse) -> Res<ResultSet> {
    again!(with!(app, id, table.db, tab, |c| browse_page(c, &table, &cols, &key, &view).await))
}

async fn browse_page(c: &mut Conn, t: &TableRef, cols: &[schema::Column], key: &[String], view: &ddl::Browse) -> Res<ResultSet> {
    let e = c.engine();
    let mut r = c.run(&ddl::browse_sql(e, t, cols, key, view).0, usize::MAX).await?;
    ddl::settle(e, &mut r, cols, key, view);
    Ok(r)
}

/// Abre la conexión de una pestaña mientras se lee la ficha de su tabla: con un servidor lejano ahorra la espera.
#[tauri::command]
async fn warm(app: S<'_>, id: String, tab: String, db: String) -> Res<()> {
    with!(app, id, db, tab, |c| { let _ = c; Ok(()) })
}

/// Valor entero de una celda que la rejilla muestra recortada.
#[tauri::command]
async fn cell_value(app: S<'_>, id: String, tab: String, table: TableRef, cols: Vec<schema::Column>, key: Vec<(String, db::Cell)>, col: String) -> Res<db::Cell> {
    again!(with!(app, id, table.db, tab, |c| read_cell(c, &table, &cols, &key, &col).await))
}

async fn read_cell(c: &mut Conn, t: &TableRef, cols: &[schema::Column], key: &[(String, db::Cell)], col: &str) -> Res<db::Cell> {
    let mut out = None;
    c.stream(&ddl::cell_sql(c.engine(), t, cols, key, col)?, true, |e| {
        if let db::Ev::Row(mut r) = e {
            out = r.pop();
        }
        Ok(())
    })
    .await?;
    out.ok_or_else(|| "La fila ya no existe o cambió su clave. Actualiza la tabla.".into())
}

#[tauri::command]
async fn count(app: S<'_>, id: String, tab: String, table: TableRef, cols: Vec<schema::Column>, view: ddl::Browse) -> Res<u64> {
    let r = again!(with!(app, id, table.db, format!("{tab}:count"), |c| c.run(&ddl::browse_sql(c.engine(), &table, &cols, &[], &view).1, 1).await))?;
    r.rows.first().and_then(|r| r[0].text()).and_then(|s| s.parse().ok()).ok_or_else(|| "No se pudo contar.".into())
}

/// Aplica todos los cambios de la rejilla en una transacción, o ninguno.
#[tauri::command]
async fn save_rows(app: S<'_>, id: String, tab: String, table: TableRef, changes: Vec<ddl::RowChange>) -> Res<()> {
    app.writable(&id).await?;
    with!(app, id, table.db, tab, |c| apply_rows(c, &table, &changes).await)
}

/// Los cambios de una tabla, sin abrir ni cerrar la transacción.
async fn write_rows(c: &mut Conn, table: &TableRef, changes: &[ddl::RowChange]) -> Res<()> {
    let cols = schema::columns(c, table).await?;
    for ch in changes {
        let (sql, p) = ddl::row_sql(c.engine(), table, &cols, ch)?;
        match c.exec_bind(&sql, &p).await? {
            1 => {}
            0 => return Err("Una de las filas ya no existe o cambió su clave. Actualiza la tabla.".into()),
            n => return Err(format!("El cambio afectaría a {n} filas.")),
        }
    }
    Ok(())
}

async fn apply_rows(c: &mut Conn, table: &TableRef, changes: &[ddl::RowChange]) -> Res<()> {
    c.exec("BEGIN").await?;
    match write_rows(c, table, changes).await {
        Ok(()) => c.exec("COMMIT").await,
        Err(m) => {
            let _ = c.exec("ROLLBACK").await;
            Err(m)
        }
    }
}

/// Ejecuta un script, o solo la sentencia bajo el cursor (posición en UTF-16, como en JavaScript).
#[tauri::command]
async fn run_sql(app: S<'_>, id: String, tab: String, db: String, sql: String, cursor: Option<usize>, sure: Option<bool>) -> Res<Vec<ResultSet>> {
    let cfg = &app.session(&id).await?.cfg;
    if cfg.env == db::Env::Prod && !cfg.read_only && sure != Some(true) {
        let risks: Vec<_> = statements(cfg.engine, &sql, cursor).into_iter().filter_map(|(a, b)| Some((&sql[a..b], guard::risk(cfg.engine, &sql[a..b])?))).collect();
        if !risks.is_empty() {
            // La interfaz lo convierte en una pregunta y repite la orden con `sure`
            return Err(format!("CONFIRMAR|{}", serde_json::to_string(&risks).unwrap()));
        }
    }
    with!(app, id, db, tab, |c| run_script(c, &sql, cursor).await)
}

/// Sentencias que se van a ejecutar: todas, o solo la del cursor.
fn statements(e: Engine, sql: &str, cursor: Option<usize>) -> Vec<(usize, usize)> {
    split::pick(e, sql, cursor)
}

async fn run_script(c: &mut Conn, sql: &str, cursor: Option<usize>) -> Res<Vec<ResultSet>> {
    let mut out = vec![];
    for (a, b) in statements(c.engine(), sql, cursor) {
        match c.run(&sql[a..b], ROW_CAP).await {
            Ok(r) => out.push(r),
            Err(m) => {
                out.push(ResultSet { sql: sql[a..b].into(), error: Some(m), ..Default::default() });
                break;
            }
        }
    }
    Ok(out)
}

#[tauri::command]
async fn cancel(app: S<'_>, id: String, tab: String) -> Res<()> {
    app.session(&id).await?.cancel(&tab).await
}

#[tauri::command]
async fn close_tab(app: S<'_>, id: String, tab: String) -> Res<()> {
    if let Ok(s) = app.session(&id).await {
        s.close(&tab).await;
        s.close_under(&format!("{tab}:")).await;
    }
    Ok(())
}

#[tauri::command]
async fn plan(app: S<'_>, id: String, change: ddl::Change) -> Res<Vec<String>> {
    let db = edits::place(&change);
    with!(app, id, db, meta(db), |c| make_plan(c, &change).await)
}

/// Siguiente valor, máximo actual y tope de una columna autoincremental.
#[tauri::command]
async fn auto_state(app: S<'_>, id: String, table: TableRef, column: String) -> Res<edits::Auto> {
    again!(with!(app, id, table.db, meta(&table.db), |c| edits::auto(c, &table, &column).await))
}

async fn make_plan(c: &mut Conn, ch: &ddl::Change) -> Res<Vec<String>> {
    let p = steps_of(c, ch).await?;
    p.iter().map(|s| c.ddl(s)).collect()
}

async fn steps_of(c: &mut Conn, ch: &ddl::Change) -> Res<Vec<String>> {
    if let Some(p) = edits::plan(c, ch).await? {
        return Ok(p);
    }
    if c.engine() == Engine::Sqlite {
        if let Some(p) = sqlite::plan(c, ch).await? {
            return Ok(p);
        }
    }
    let mut p = ddl::plan(c.engine(), ch)?;
    if let ddl::Change::ChangeColumn { table, old, new } = ch {
        // MariaDB quita el CHECK propio de la columna (el de JSON, por ejemplo) si no se repite
        if c.engine() == Engine::Mysql && c.maria().await? {
            if let (Some(k), Some(s)) = (schema::column_check(c, table, &old.name).await?, p.iter_mut().find(|s| s.contains(" CHANGE COLUMN "))) {
                *s += &k.replace(&ddl::ident(Engine::Mysql, &old.name), &ddl::ident(Engine::Mysql, &new.name));
            }
        }
    }
    Ok(p)
}

/// Tablas, columnas y relaciones de una base, para el diagrama.
#[tauri::command]
async fn diagram(app: S<'_>, id: String, db: String) -> Res<Vec<schema::Table>> {
    again!(with!(app, id, db, meta(&db), |c| schema::tables(c, &db).await))
}

/// Una de las dos bases que se comparan.
#[derive(serde::Deserialize)]
struct Place {
    id: String,
    db: String,
}

#[tauri::command]
async fn compare_shape(app: S<'_>, tab: String, a: Place, b: Place, only: Option<Vec<compare::Only>>) -> Res<compare::Shape> {
    both!(app, tab, a, b, |x, y| compare::shape(x, y, only.as_deref()).await)
}

#[tauri::command]
async fn compare_rows(app: S<'_>, tab: String, a: Place, b: Place, schema: String, name: String, limit: Option<usize>, ids: Option<Vec<String>>) -> Res<compare::RowDiff> {
    both!(app, tab, a, b, |x, y| compare::rows(x, y, &schema, &name, limit, ids.as_deref()).await)
}

/// Deja la base B como la A: copia de seguridad, estructura y datos, en ese orden.
#[tauri::command]
async fn sync(app: S<'_>, win: tauri::Window, tab: String, a: Place, b: Place, stmts: Vec<compare::Stmt>, tables: Vec<compare::RowsOf>, backup: Option<String>) -> Res<compare::Synced> {
    use tauri::Emitter;
    app.writable(&b.id).await?;
    // Las mismas ranuras que abre `both!`: por ahí llega la orden de detener
    let (la, lb) = (app.session(&a.id).await?.slot(&format!("{tab}:a:{}", a.db)).await, app.session(&b.id).await?.slot(&format!("{tab}:b:{}", b.db)).await);
    let say = |s: String| {
        let _ = win.emit("sync", s);
        if la.stopped() || lb.stopped() {
            la.resume(); // lo que venga después es deshacer
            lb.resume();
            return Err("Se detuvo antes de terminar.".to_string());
        }
        Ok(())
    };
    let folder = app.file.with_file_name("copias");
    if !stmts.is_empty() {
        versions::auto(&app, &win, &b.id, &b.db, "Antes de igualar con otra base de datos").await;
    }
    both!(app, tab, a, b, |x, y| compare::sync(x, y, stmts, &tables, backup.as_deref().map(|n| (folder.as_path(), n)), &say).await)
}

/// Aplica un cambio de estructura ya revisado.
#[tauri::command]
async fn apply(app: S<'_>, win: tauri::Window, id: String, db: String, change: ddl::Change) -> Res<()> {
    let ses = app.writable(&id).await?;
    let at = edits::place(&change);
    let sqls = with!(app, id, at, meta(at), |c| make_plan(c, &change).await)?;
    let _gone = if let ddl::Change::DropDb { name } = &change { Some(app.jobs.start("", None, &[(&ses, "", name, jobs::Use::Drop)])?) } else { None };
    versions::before(&app, &win, &id, &db, &change).await;
    if let ddl::Change::DropDb { .. } = change {
        ses.close_all().await; // PostgreSQL no borra una base con conexiones abiertas
    }
    with!(app, id, db, format!("ddl:{db}"), |c| apply_ddl(c, &sqls).await)
}

async fn apply_ddl(c: &mut Conn, sqls: &[String]) -> Res<()> {
    if sqls.first().is_some_and(|s| s == sqlite::BEFORE[0]) {
        return sqlite::run(c, sqls).await;
    }
    // MySQL confirma cada DDL por su cuenta; los otros motores permiten deshacer el conjunto
    if sqls.len() == 1 || c.engine() == Engine::Mysql {
        for (i, s) in sqls.iter().enumerate() {
            c.exec(s).await.map_err(|m| if i == 0 { m } else { format!("{m} Lo anterior ya se aplicó: {}. Actualiza la tabla.", sqls[..i].join("; ")) })?;
        }
        return Ok(());
    }
    c.exec("BEGIN").await?;
    for s in sqls {
        if let Err(m) = c.exec(s).await {
            let _ = c.exec("ROLLBACK").await;
            return Err(m);
        }
    }
    c.exec("COMMIT").await
}

/// `rows`: filas que se esperan, si se saben.
#[tauri::command]
async fn export_query(app: S<'_>, id: String, job: String, db: String, sql: String, path: PathBuf, format: String, target: String, rows: Option<u64>) -> Res<u64> {
    jobs::export(&app, &id, &job, &db, &path, async |c, m| {
        m.plan(vec![rows]);
        io::export_query(c, &sql, &path, &format, &target, m).await
    })
    .await
}

#[tauri::command]
async fn export_table(app: S<'_>, id: String, job: String, table: TableRef, path: PathBuf, format: String, view: ddl::Browse, rows: Option<u64>) -> Res<u64> {
    jobs::export(&app, &id, &job, &table.db, &path, async |c, m| {
        m.plan(vec![rows]);
        let cols = schema::columns(c, &table).await?;
        let (_, count) = ddl::browse_sql(c.engine(), &table, &cols, &[], &view);
        let sql = count.replacen("SELECT COUNT(*)", "SELECT *", 1);
        io::export_query(c, &sql, &path, &format, &table.name, m).await
    })
    .await
}

#[tauri::command]
async fn dump(app: S<'_>, id: String, job: String, dbs: Vec<io::Pick>, path: PathBuf, to: io::To, parts: io::Parts) -> Res<u64> {
    dump_to(&app, &id, &job, &dbs, &path, to, parts).await
}

async fn dump_to(app: &App, id: &str, job: &str, dbs: &[io::Pick], path: &Path, to: io::To, parts: io::Parts) -> Res<u64> {
    let mut out = io::Out::to(path, to)?;
    let cfg = &app.session(id).await?.cfg;
    out.alias = (cfg.engine == db::Engine::Sqlite).then(|| cfg.name.clone());
    let names: Vec<_> = dbs.iter().map(|d| d.db.as_str()).collect();
    // Con varias en un mismo archivo, cada una tiene que decir cuál es
    let named = dbs.len() > 1 && to != io::To::Dir;
    let mut n = 0;
    jobs::export_each(app, id, job, &names, path, async |i, c, m| {
        n += io::dump_into(c, &dbs[i].db, &mut out, &dbs[i].only, parts, named, m).await?;
        Ok(())
    })
    .await?;
    out.finish()?;
    Ok(n)
}

/// Como `dump`, pero devuelve el texto para el portapapeles.
#[tauri::command]
async fn dump_text(app: S<'_>, id: String, job: String, dbs: Vec<io::Pick>, parts: io::Parts) -> Res<(u64, String)> {
    const MOST: u64 = 64 << 20;
    let tmp = std::env::temp_dir().join(format!("beavon-{}.sql", uuid::Uuid::new_v4()));
    let n = dump_to(&app, &id, &job, &dbs, &tmp, io::To::File, parts).await?;
    let size = std::fs::metadata(&tmp).map_or(0, |m| m.len());
    let text = if size > MOST { Err(format!("Son {} MB, demasiado para el portapapeles. Guárdalo en un archivo.", size >> 20)) } else { std::fs::read_to_string(&tmp).map_err(io::io) };
    let _ = std::fs::remove_file(&tmp);
    Ok((n, text?))
}

/// Filas que lleva la importación `job`.
#[tauri::command]
async fn job_rows(app: S<'_>, id: String, job: String) -> Res<u64> {
    Ok(app.session(&id).await?.slot(&job).await.rows.load(std::sync::atomic::Ordering::Relaxed))
}

#[tauri::command]
async fn import_sql(app: S<'_>, win: tauri::Window, id: String, db: String, path: PathBuf) -> Res<io::Imported> {
    use tauri::Emitter;
    let ses = app.writable(&id).await?;
    if !db.is_empty() {
        versions::auto(&app, &win, &id, &db, "Antes de importar un archivo SQL").await;
    }
    let key = format!("import:{db}");
    let r = with!(app, id, db, key, |c| {
        let mut last: Option<std::time::Instant> = None;
        let say = |bytes: u64, total: u64, done: usize| {
            if bytes == total || last.map_or(true, |t| t.elapsed().as_millis() >= 200) {
                last = Some(std::time::Instant::now());
                let _ = win.emit("import-progress", serde_json::json!({ "id": id, "db": db, "bytes": bytes, "total": total, "done": done }));
            }
        };
        import::run(c, &path, &db, say).await
    });
    ses.close(&key).await; // el script puede dejar SET o USE activos
    r
}

/// Qué es un .sql, por su principio: motor, base que crea y tamaño.
#[tauri::command(async)]
fn sql_file_info(path: PathBuf) -> Res<import::Info> {
    import::info(&path)
}

#[tauri::command(async)]
fn csv_preview(path: PathBuf) -> Res<io::CsvPreview> {
    io::csv_preview(&path)
}

#[tauri::command]
async fn import_csv(app: S<'_>, id: String, job: String, table: TableRef, path: PathBuf, map: Vec<String>, empty_null: bool) -> Res<u64> {
    app.writable(&id).await?;
    let r = with!(app, id, table.db, job, |c| io::import_csv(c, &table, &path, &map, empty_null).await);
    app.session(&id).await?.close(&job).await;
    r
}

fn sql_file(path: &Path) -> Res<()> {
    let ok = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("sql") || e.eq_ignore_ascii_case("txt"));
    ok.then_some(()).ok_or_else(|| "Solo se admiten archivos .sql o .txt.".into())
}

#[tauri::command(async)]
fn read_script(path: PathBuf) -> Res<String> {
    sql_file(&path)?;
    let mb = std::fs::metadata(&path).map_or(0, |m| m.len() >> 20);
    if mb >= 20 {
        return Err(format!("El archivo ocupa {mb} MB, demasiado para el editor. Impórtalo directamente en una base de datos."));
    }
    import::read_text(&path)
}

#[tauri::command]
fn write_script(path: PathBuf, text: String) -> Res<()> {
    sql_file(&path)?;
    std::fs::write(path, text).map_err(|e| format!("No se pudo guardar: {e}"))
}

/// Archivos .sql y proyectos .beavon con los que Windows abrió la app y que la interfaz aún no ha recogido.
#[derive(Default)]
struct SqlFiles(std::sync::Mutex<Vec<PathBuf>>);

fn sql_args(args: impl Iterator<Item = String>, cwd: &Path) -> Vec<PathBuf> {
    args.skip(1).map(|a| cwd.join(a)).filter(|p| (sql_file(p).is_ok() || project::is_file(p)) && p.is_file()).collect()
}

#[tauri::command]
fn opened_files(o: State<'_, SqlFiles>) -> Vec<PathBuf> {
    std::mem::take(&mut *o.0.lock().unwrap())
}

fn main() {
    let context = tauri::generate_context!();
    let mut app = tauri::Builder::default();
    // Abrir la app otra vez da otra ventana del mismo proceso; un archivo va a la que ya hay. Con carpeta de datos propia cada copia va por su cuenta.
    if std::env::var_os("CASTORSIN_DATA").is_none() {
        #[cfg(windows)]
        window::identify(&context.config().identifier);
        app = app.plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            let files = sql_args(args.into_iter(), Path::new(&cwd));
            if !files.is_empty() {
                app.state::<SqlFiles>().0.lock().unwrap().extend(files);
                return window::files(app);
            }
            let app = app.clone();
            tauri::async_runtime::spawn(async move { window::open(&app, None, None) });
        }));
    }
    app.manage(window::Windows::default())
        .manage(SqlFiles(std::sync::Mutex::new(sql_args(std::env::args(), &std::env::current_dir().unwrap_or_default()))))
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // CASTORSIN_DATA permite usar otra carpeta de datos (pruebas, copia portátil)
            let dir = std::env::var_os("CASTORSIN_DATA").map(PathBuf::from).map_or_else(|| app.path().app_config_dir(), Ok)?;
            isar::clean(&dir.join("connections.json"));
            app.manage(App { file: dir.join("connections.json"), sessions: Default::default(), saving: Default::default(), jobs: Default::default(), used: Default::default(), bar: std::env::var_os("CASTORSIN_DATA").is_none().then(|| app.config().identifier.clone()) });
            project::taskbar(&app.state::<App>());
            window::remember(&app.get_webview_window("main").ok_or("sin ventana")?, dir.join("ventana.json"), None);
            app.manage(simulate::Sims::default());
            let h = app.handle().clone();
            tauri::async_runtime::spawn(async move { simulate::sweep(&h.state::<App>(), &h.state::<simulate::Sims>(), None).await });
            let win = app.handle().clone();
            tauri::async_runtime::spawn(output::deliver(move |v| { let _ = tauri::Emitter::emit(&win, "sql", v); }));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            connections, save_connection, delete_connection, ssh_trust, ssh_forget, test_connection, connect, disconnect, is_open, window::new_window, window::move_tab, window::take_tabs, window::tab_taken, create_sqlite, databases, objects, table_info, complete::completions, complete::redact, explain::explain,
            browse, warm, cell_value, count, save_rows, run_sql, cancel, close_tab, plan, apply, auto_state, diagram, compare_shape, compare_rows, sync, export_query, export_table, dump, dump_text, job_rows, jobs::jobs, jobs::job_stop, import_sql, sql_file_info, opened_files, csv_preview, import_csv, read_script,
            ai::ai_settings, ai::ai_save, ai::ai_key, ai::ai_models, ai::ai_install, ai::ai_status, ai::ai_preview, ai::ai_ask, ai::ai_cancel,
            project::projects, project::project_open, project::project_create, project::project_edit, project::project_forget, project::project_pin, project::project_shortcut,
            simulate::sim_plan, simulate::sim_start, simulate::sim_run, simulate::sim_diff, simulate::sim_review, simulate::sim_apply, simulate::sim_stop, simulate::sim_end,
            program::programs, program::program_code, program::program_save, program::program_call, results::result_sources, results::result_save, results::sql_params, results::bind_sql, hunt::hunt, weight::weight,
            server::procs, server::proc_kill, server::maintain, users::users, users::user_access, users::user_plan, users::user_apply,
            write_script, transfer::transfer, versions::versions, versions::version_save, versions::version_edit, versions::version_delete, versions::version_compare, versions::version_plan, versions::version_restore
        ])
        .build(context)
        .expect("no se pudo iniciar Beavon")
        .run(|h, e| {
            if let tauri::RunEvent::Exit = e {
                let app = h.state::<App>();
                tauri::async_runtime::block_on(async { app.sessions.lock().await.clear() });
                let _ = (0..20).any(|_| isar::clean(&app.file) || { std::thread::sleep(std::time::Duration::from_millis(100)); false });
            }
        });
}
