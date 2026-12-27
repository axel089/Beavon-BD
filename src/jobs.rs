//! Exportaciones y copias en segundo plano: cuánto llevan, cómo se detienen y qué no puede coincidir.
use crate::{
    db::{Config, Conn, Engine, Res, Session},
    simulate, App, S,
};
use serde::Serialize;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

/// Avance de un trabajo. Las estimaciones se fijan al empezar, así que nunca retrocede.
#[derive(Default)]
pub struct Meter {
    now: Mutex<Now>,
    stop: AtomicBool,
}

#[derive(Default)]
struct Now {
    text: String,
    /// Filas estimadas de cada tabla, en el orden en que se recorren.
    est: Vec<Option<u64>>,
    /// Tablas acabadas y sus filas.
    done: usize,
    before: u64,
    /// Base de datos en curso y cuántas son; (0, 0) si es una sola.
    leg: (usize, usize),
    /// Filas de la tabla en curso.
    rows: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct Step {
    pub id: String,
    pub text: String,
    pub done: usize,
    pub total: usize,
    pub rows: u64,
    /// De 0 a 1; vacío si no se conoce el total.
    pub part: Option<f64>,
}

impl Meter {
    pub fn say(&self, text: &str) {
        self.now.lock().unwrap().text = text.into();
    }

    pub fn plan(&self, est: Vec<Option<u64>>) {
        self.now.lock().unwrap().est = est;
    }

    /// Empieza otra base de datos del mismo trabajo.
    pub fn leg(&self, i: usize, of: usize) {
        let mut n = self.now.lock().unwrap();
        *n = Now { before: n.before + n.rows, leg: (i, of), ..Default::default() };
    }

    /// Filas leídas de la tabla en curso.
    pub fn rows(&self, n: u64) {
        self.now.lock().unwrap().rows = n;
    }

    /// La tabla en curso terminó.
    pub fn next(&self) {
        let mut n = self.now.lock().unwrap();
        n.before += std::mem::take(&mut n.rows);
        n.done += 1;
    }

    /// Falla si se pidió detener el trabajo.
    pub fn check(&self) -> Res<()> {
        if self.stop.load(Ordering::Relaxed) { Err("Se detuvo antes de terminar.".into()) } else { Ok(()) }
    }

    /// Desde aquí solo se deshace: una orden de detener que llegue tarde no debe cortarlo.
    pub fn seal(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn step(&self) -> Step {
        let n = self.now.lock().unwrap();
        // Si falta alguna estimación, todas las tablas pesan lo mismo
        let all = n.est.iter().all(Option::is_some);
        let weight = |e: &Option<u64>| e.filter(|_| all).map_or(1.0, |e| e as f64 + 1.0);
        let here = n.est.get(n.done).map_or(0.0, |e| e.filter(|e| *e > 0).map_or(0.0, |x| weight(e) * (n.rows as f64 / x as f64).min(1.0)));
        let gone: f64 = n.est.iter().take(n.done).map(weight).sum();
        let known = n.est.len() > 1 || n.est.first().is_some_and(|e| e.is_some_and(|e| e > 0));
        // Lo que falta tras la última fila (índices, vistas, cerrar el archivo) también es trabajo
        let part = known.then(|| ((gone + here) / n.est.iter().map(weight).sum::<f64>()).min(0.99));
        let part = if n.leg.1 > 1 { Some((n.leg.0 as f64 + part.unwrap_or(0.0)) / n.leg.1 as f64) } else { part };
        Step { id: String::new(), text: n.text.clone(), done: n.done.min(n.est.len()), total: n.est.len(), rows: n.before + n.rows, part }
    }
}

/// Lo que un trabajo hace con una base.
#[derive(Clone, Copy, PartialEq)]
pub enum Use {
    Read,
    Write,
    /// La borra, y quizá la vuelve a crear.
    Drop,
}

struct Used {
    ses: Arc<Session>,
    /// Hueco de conexión que se corta para detenerlo.
    slot: String,
    place: String,
    how: Use,
}

pub struct Job {
    id: String,
    pub meter: Meter,
    file: Option<String>,
    uses: Vec<Used>,
}

#[derive(Default)]
pub struct Jobs(Mutex<Vec<Arc<Job>>>);

/// Mantiene apuntado el trabajo mientras dura.
pub struct Ticket<'a>(&'a Jobs, Arc<Job>);

impl std::ops::Deref for Ticket<'_> {
    type Target = Job;
    fn deref(&self) -> &Job {
        &self.1
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.0 .0.lock().unwrap().retain(|j| !Arc::ptr_eq(j, &self.1));
    }
}

/// El mismo archivo, se escriba como se escriba su ruta.
fn file_key(p: &Path) -> String {
    let dir = p.parent().and_then(|d| d.canonicalize().ok());
    dir.zip(p.file_name()).map_or(p.into(), |(d, n)| d.join(n)).to_string_lossy().to_lowercase()
}

/// La misma base, aunque se llegue por otra conexión guardada.
fn place(c: &Config, db: &str) -> String {
    if c.engine == Engine::Sqlite {
        return file_key(Path::new(&c.database));
    }
    let at = simulate::server(c).to_lowercase().replacen("localhost", "127.0.0.1", 1);
    let db = if c.engine == Engine::Mysql { db.to_lowercase() } else { db.into() };
    format!("{at}|{db}")
}

impl Jobs {
    /// Apunta un trabajo, o dice por qué no puede coincidir con los que hay. `uses`: conexión, hueco, base y qué hace con ella.
    pub fn start(&self, id: &str, file: Option<&Path>, uses: &[(&Arc<Session>, &str, &str, Use)]) -> Res<Ticket<'_>> {
        let file = file.map(file_key);
        let uses: Vec<(Used, &str)> = uses.iter().map(|(s, slot, db, how)| (Used { ses: (*s).clone(), slot: slot.to_string(), place: place(&s.cfg, db), how: *how }, if s.cfg.engine == Engine::Sqlite { &*s.cfg.name } else { *db })).collect();
        let mut all = self.0.lock().unwrap();
        for j in all.iter() {
            if file.is_some() && j.file == file {
                return Err("Otra exportación ya está escribiendo en ese archivo. Espera a que termine o elige otro nombre.".into());
            }
            for (u, name) in &uses {
                for o in j.uses.iter().filter(|o| o.place == u.place) {
                    match (u.how, o.how) {
                        (Use::Drop, _) => return Err(format!("«{name}» no se puede borrar: hay una exportación o una copia que la está usando. Espera a que termine o deténla.")),
                        (_, Use::Drop) => return Err(format!("Otro trabajo está borrando «{name}» para crearla de nuevo. Espera a que termine.")),
                        // Dos copias a la vez podrían sustituirse las tablas y deshacer lo que hizo la otra
                        (Use::Write, Use::Write) => return Err(format!("Ya hay otra copia en marcha hacia «{name}». Espera a que termine.")),
                        _ => {}
                    }
                }
            }
        }
        let job = Arc::new(Job { id: id.into(), meter: Meter::default(), file, uses: uses.into_iter().map(|u| u.0).collect() });
        all.push(job.clone());
        Ok(Ticket(self, job))
    }

    pub fn steps(&self) -> Vec<Step> {
        self.0.lock().unwrap().iter().map(|j| Step { id: j.id.clone(), ..j.meter.step() }).collect()
    }

    /// Detiene solo ese trabajo, aunque su conexión ya se haya cerrado en la interfaz.
    pub async fn stop(&self, id: &str) -> Res<()> {
        let Some(j) = self.0.lock().unwrap().iter().find(|j| j.id == id).cloned() else { return Ok(()) };
        if j.meter.stop.swap(true, Ordering::Relaxed) {
            return Ok(());
        }
        futures_util::future::join_all(j.uses.iter().map(|u| u.ses.cancel(&u.slot))).await.into_iter().collect()
    }
}

/// Ejecuta `f` fuera de los hilos que atienden al resto de la aplicación: formatear filas y escribir en disco los ocuparía enteros.
pub fn apart<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}

/// Exportación a un archivo, con su propia conexión.
pub async fn export(app: &App, id: &str, job: &str, db: &str, path: &Path, mut f: impl AsyncFnMut(&mut Conn, &Meter) -> Res<u64>) -> Res<u64> {
    let mut n = 0;
    export_each(app, id, job, &[db], path, async |_, c, m| {
        n = f(c, m).await?;
        Ok(())
    })
    .await?;
    Ok(n)
}

/// Lo mismo con varias bases de la conexión, una tras otra: `f` recibe el número de cada una.
pub async fn export_each(app: &App, id: &str, job: &str, dbs: &[&str], path: &Path, mut f: impl AsyncFnMut(usize, &mut Conn, &Meter) -> Res<()>) -> Res<()> {
    let ses = app.session(id).await?;
    let uses: Vec<_> = dbs.iter().map(|db| (&ses, job, *db, Use::Read)).collect();
    let j = app.jobs.start(job, Some(path), &uses)?;
    apart(async {
        for (i, db) in dbs.iter().enumerate() {
            j.meter.check()?;
            j.meter.leg(i, dbs.len());
            let slot = ses.slot(job).await;
            let r = async {
                let mut g = ses.ready(&slot, db).await?;
                j.meter.check()?; // pudo pedirse mientras conectaba
                f(i, &mut g.as_mut().unwrap().0, &j.meter).await
            }
            .await;
            ses.close(job).await;
            r?;
        }
        Ok(())
    })
}

/// Avance de lo que hay en marcha. La interfaz lo pide cada poco: así ningún trabajo la inunda de eventos.
#[tauri::command(async)]
pub fn jobs(app: S<'_>) -> Vec<Step> {
    app.jobs.steps()
}

#[tauri::command]
pub async fn job_stop(app: S<'_>, job: String) -> Res<()> {
    app.jobs.stop(&job).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{compare::Side, io, tests::cfg};
    use std::time::Duration;

    #[test]
    fn progress() {
        assert_eq!(Meter::default().step().part, None, "sin plan no hay porcentaje");
        // La estimación se queda corta en la primera y larga en la tercera
        for est in [vec![Some(10), Some(0), Some(100)], vec![Some(10), None, Some(100)]] {
            let m = Meter::default();
            m.plan(est);
            let mut last = 0.0;
            for real in [40, 7, 30] {
                for n in 1..=real {
                    m.rows(n);
                    let p = m.step().part.unwrap();
                    assert!(p >= last && p < 1.0, "{last} → {p}");
                    last = p;
                }
                m.next();
            }
            let s = m.step();
            assert_eq!((s.done, s.total, s.rows), (3, 3, 77));
            assert!(s.part.unwrap() >= last);
        }
        for one in [None, Some(0)] {
            let m = Meter::default();
            m.plan(vec![one]);
            m.rows(5);
            assert_eq!((m.step().part, m.step().rows), (None, 5), "una sola tabla sin estimación");
        }
    }

    /// Dos volcados a la vez de la misma conexión, detener un tercero y lo que no puede coincidir.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn together() {
        let dir = std::env::temp_dir().join(format!("castorsin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for (e, port, user) in [(Engine::Sqlite, "", ""), (Engine::Mysql, "CASTORSIN_TEST_MYSQL", "root"), (Engine::Postgres, "CASTORSIN_TEST_PG", "postgres")] {
            let mut c = cfg(e, 0, user, "");
            let db = if e == Engine::Sqlite {
                c.database = dir.join("a.db").to_string_lossy().into();
                std::fs::write(&c.database, "").unwrap();
                "main"
            } else {
                let Ok(p) = std::env::var(port) else { continue };
                c.port = p.parse().unwrap();
                let mut k = Conn::open(&c, "", "").await.unwrap();
                k.exec("DROP DATABASE IF EXISTS j_a").await.unwrap();
                k.exec("CREATE DATABASE j_a").await.unwrap();
                "j_a"
            };
            let mut k = Conn::open(&c, "", if db == "main" { "" } else { db }).await.unwrap();
            let id = match e {
                Engine::Sqlite => "integer primary key",
                Engine::Mysql => "int primary key auto_increment",
                Engine::Postgres => "serial primary key",
            };
            for t in ["uno", "dos"] {
                k.exec(&format!("create table {t}(id {id}, v varchar(200))")).await.unwrap();
                k.exec(&format!("insert into {t}(v) values ('O''Ñ{}')", "x".repeat(150))).await.unwrap();
                for _ in 0..15 {
                    k.exec(&format!("insert into {t}(v) select v from {t}")).await.unwrap();
                }
                if e != Engine::Sqlite {
                    k.exec(&format!("analyze {}{t}", if e == Engine::Mysql { "table " } else { "" })).await.unwrap();
                }
            }
            let want = dir.join("bueno.sql");
            assert_eq!(io::dump(&mut k, db, &want, &[], true, true).await.unwrap(), 1 << 16);
            let want = std::fs::read(want).unwrap();

            let app = App { file: dir.join("connections.json"), sessions: Default::default(), saving: Default::default(), jobs: Default::default(), used: Default::default(), bar: None };
            let ses = Arc::new(Session::new(c.clone(), String::new()));
            app.sessions.lock().await.insert("c".into(), ses.clone());
            let app = Arc::new(app);
            let go = |job: &'static str| {
                let (app, path) = (app.clone(), dir.join(format!("{job}.sql")));
                let parts = io::Parts { base: io::Make::None, tables: io::Make::Replace, rows: io::Rows::Insert, ..Default::default() };
                // Como en la aplicación: cada orden es una tarea
                tokio::spawn(async move { export(&app, "c", job, db, &path, async |c, m| io::dump_parts(c, db, &path, &[], parts, m).await).await })
            };
            // «c» sustituiría un archivo que ya existe
            std::fs::write(dir.join("c.sql"), "anterior").unwrap();
            let (a, b, cut) = (go("a"), go("b"), go("c"));
            let (mut last, mut most, mut asked, mut slow) = (std::collections::HashMap::<String, (f64, u64)>::new(), 0, false, Duration::ZERO);
            while !(a.is_finished() && b.is_finished()) {
                // Con un solo hilo, cualquier otra orden sigue contestando enseguida
                let t = std::time::Instant::now();
                tokio::spawn(async {}).await.unwrap();
                slow = slow.max(t.elapsed());
                let l = app.jobs.steps();
                most = most.max(l.iter().filter(|s| s.rows > 0).count());
                for s in l {
                    let p = s.part.unwrap_or(0.0);
                    let old = last.insert(s.id.clone(), (p, s.rows)).unwrap_or_default();
                    assert!(p >= old.0 && p < 1.0 && s.rows >= old.1, "{e:?}: {old:?} → {s:?}");
                    if s.id == "c" && s.rows > 0 && !asked {
                        asked = true;
                        assert!(go("a").await.unwrap().unwrap_err().contains("ese archivo"), "{e:?}");
                        assert!(app.jobs.start("x", None, &[(&ses, "x", db, Use::Drop)]).err().unwrap().contains("no se puede borrar"), "{e:?}");
                        ses.close_all().await; // borrar otra base no debe soltar estas conexiones
                        app.jobs.stop("c").await.unwrap();
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            assert!(cut.await.unwrap().is_err() && asked, "{e:?}: el tercero se detuvo");
            assert_eq!((a.await.unwrap().unwrap(), b.await.unwrap().unwrap()), (1 << 16, 1 << 16), "{e:?}");
            assert!(most >= 2, "{e:?}: avanzaban a la vez");
            println!("{e:?}: {slow:?}");
            assert!(slow < Duration::from_millis(200), "{e:?}: {slow:?}");
            for f in ["a.sql", "b.sql"] {
                assert!(std::fs::read(dir.join(f)).unwrap() == want, "{e:?}: {f} está completo");
            }
            assert_eq!(std::fs::read_to_string(dir.join("c.sql")).unwrap(), "anterior", "{e:?}: lo detenido no toca el archivo que había");
            assert!(!std::fs::read_dir(&dir).unwrap().any(|f| f.unwrap().path().to_string_lossy().ends_with(".parcial")), "{e:?}");
            assert!(app.jobs.steps().is_empty(), "{e:?}: al acabar se quitan solos");

            // Dos copias de seguridad con el mismo nombre no se pisan
            let mut k2 = Conn::open(&ses.cfg, "", if db == "main" { "" } else { db }).await.unwrap();
            let (mut x, mut y) = (Side { db, c: &mut k }, Side { db, c: &mut k2 });
            let (x, y) = tokio::join!(crate::compare::copy(&mut x, &dir, "igual"), crate::compare::copy(&mut y, &dir, "igual"));
            let (x, y) = (x.unwrap(), y.unwrap());
            assert!(x != y && std::fs::metadata(&x).unwrap().len() == std::fs::metadata(&y).unwrap().len(), "{x} {y}");

            // Dos copias hacia la misma base, también por otra conexión guardada
            let other = Arc::new(Session::new(Config { host: "LOCALHOST".into(), ..c }, String::new()));
            let one = app.jobs.start("p", None, &[(&ses, "p", db, Use::Write)]).ok().unwrap();
            assert!(app.jobs.start("q", None, &[(&other, "q", db, Use::Write)]).err().unwrap().contains("otra copia"));
            assert!(app.jobs.start("q", None, &[(&other, "q", db, Use::Read)]).is_ok());
            drop(one);
            let _gone = app.jobs.start("p", None, &[(&ses, "p", db, Use::Drop)]).ok().unwrap();
            assert!(app.jobs.start("q", None, &[(&other, "q", db, Use::Read)]).err().unwrap().contains("borrando"));
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
