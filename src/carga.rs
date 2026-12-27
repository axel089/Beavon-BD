//! Medidas con bases grandes y servidores lejanos. Solo se ejecutan con CASTORSIN_CARGA=<carpeta con grande.db y quinientas.db>.
//! Las bases tienda_carga_big y tienda_carga_500 se generan aparte.
use crate::{db::*, ddl::{browse_sql, Browse}, io, schema::{self, TableRef}, *};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::{TcpListener, TcpStream}};

/// Servidor lejano de mentira: reenvía a un puerto local con retraso, cuenta idas y vueltas, corta y se cuelga.
#[derive(Default)]
pub struct Proxy {
    pub port: u16,
    pub ms: AtomicU64,
    pub trips: AtomicUsize,
    pub opened: AtomicUsize,
    pub hung: AtomicBool,
    cut: tokio::sync::Notify,
}

impl Proxy {
    pub async fn start(to: u16, ms: u64) -> Arc<Proxy> {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p = Arc::new(Proxy { port: l.local_addr().unwrap().port(), ms: ms.into(), ..Default::default() });
        let me = p.clone();
        tokio::spawn(async move {
            while let Ok((a, _)) = l.accept().await {
                let me = me.clone();
                tokio::spawn(async move {
                    let Ok(b) = TcpStream::connect(("127.0.0.1", to)).await else { return };
                    me.opened.fetch_add(1, Relaxed);
                    let _ = (a.set_nodelay(true), b.set_nodelay(true));
                    tokio::time::sleep(Duration::from_millis(me.ms.load(Relaxed))).await; // apertura TCP
                    let ((ar, aw), (br, bw)) = (a.into_split(), b.into_split());
                    let asking = Arc::new(AtomicBool::new(false));
                    tokio::select! {
                        _ = me.pipe(ar, bw, asking.clone(), true) => {}
                        _ = me.pipe(br, aw, asking, false) => {}
                        _ = me.cut.notified() => {}
                    }
                });
            }
        });
        p
    }

    async fn pipe(&self, mut r: tokio::net::tcp::OwnedReadHalf, mut w: tokio::net::tcp::OwnedWriteHalf, asking: Arc<AtomicBool>, up: bool) {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Instant, Vec<u8>)>(1024);
        let read = async move {
            let mut b = vec![0; 65536];
            while let Ok(n) = r.read(&mut b).await {
                if n == 0 {
                    break;
                }
                if up && !asking.swap(true, Relaxed) {
                    self.trips.fetch_add(1, Relaxed);
                } else if !up {
                    asking.store(false, Relaxed);
                }
                if tx.send((Instant::now() + Duration::from_millis(self.ms.load(Relaxed) / 2), b[..n].to_vec())).await.is_err() {
                    break;
                }
            }
        };
        let write = async move {
            while let Some((at, b)) = rx.recv().await {
                tokio::time::sleep_until(at.into()).await;
                while self.hung.load(Relaxed) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                if w.write_all(&b).await.is_err() {
                    break;
                }
            }
        };
        tokio::join!(read, write);
    }

    pub fn cut(&self) {
        self.cut.notify_waiters();
    }
}

fn dir() -> Option<PathBuf> {
    std::env::var_os("CASTORSIN_CARGA").map(PathBuf::from)
}
pub fn cfg(engine: Engine, port: u16, database: &str) -> Config {
    let user = if engine == Engine::Postgres { "postgres" } else { "root" };
    serde_json::from_value(serde_json::json!({ "id": "carga", "name": "carga", "engine": engine, "host": "127.0.0.1", "port": port, "user": user, "database": database })).unwrap()
}
fn engines(d: &std::path::Path, big: bool) -> Vec<(Engine, Config, String)> {
    let db = if big { "tienda_carga_big" } else { "tienda_carga_500" };
    vec![
        (Engine::Mysql, cfg(Engine::Mysql, 33999, ""), db.into()),
        (Engine::Postgres, cfg(Engine::Postgres, 54999, ""), db.into()),
        (Engine::Sqlite, cfg(Engine::Sqlite, 0, d.join(if big { "grande.db" } else { "quinientas.db" }).to_str().unwrap()), "main".into()),
    ]
}
fn tr(e: Engine, db: &str, n: &str) -> TableRef {
    TableRef { db: db.into(), schema: if e == Engine::Postgres { "public".into() } else { String::new() }, name: n.into() }
}
fn show(e: Engine, what: &str, t: Instant) {
    println!("{e:?}\t{what}\t{} ms", t.elapsed().as_millis());
}
/// Memoria del proceso en MB (actual, máxima).
fn mem() -> (u64, u64) {
    let o = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &format!("$p=Get-Process -Id {}; \"$([int]($p.WorkingSet64/1MB)) $([int]($p.PeakWorkingSet64/1MB))\"", std::process::id())]).output().unwrap();
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    let v: Vec<u64> = s.split(' ').filter_map(|x| x.parse().ok()).collect();
    (v[0], v[1])
}

async fn view(c: &mut Conn, t: &TableRef, v: Browse) -> ResultSet {
    let i = schema::table(c, t).await.unwrap();
    // Como la interfaz: recorta si la ficha lo aconseja y da el total cuando lo conoce
    let v = Browse { wide: i.wide, total: (t.name == "grande" && v.search.is_empty()).then_some(3_000_000), ..v };
    browse_page(c, t, &i.columns, &i.key, &v).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn grandes() {
    let Some(d) = dir() else { return };
    for (e, cfg, db) in engines(&d, true) {
        let mut c = Conn::open(&cfg, "", &db).await.unwrap();
        let t = Instant::now();
        schema::objects(&mut c, &db).await.unwrap();
        show(e, "abrir base", t);
        let (g, p) = (tr(e, &db, "grande"), tr(e, &db, "pesada"));
        let page = || Browse { limit: 500, ..Default::default() };
        let t = Instant::now();
        view(&mut c, &g, page()).await;
        show(e, "abrir tabla", t);
        let i = schema::table(&mut c, &g).await.unwrap();
        let t = Instant::now();
        c.texts(&browse_sql(e, &g, &i.columns, &i.key, &page()).1).await.unwrap();
        show(e, "contar", t);
        for (n, v) in [
            ("ordenar sin índice", Browse { sort: Some("nombre".into()), ..page() }),
            ("última página", Browse { offset: 2_999_500, ..page() }),
            ("página del medio", Browse { offset: 1_500_000, ..page() }),
            ("última página ordenada", Browse { offset: 2_999_500, sort: Some("nombre".into()), ..page() }),
            ("buscar algo raro", Browse { search: "u2999999@".into(), ..page() }),
        ] {
            let t = Instant::now();
            view(&mut c, &g, v).await;
            show(e, n, t);
        }
        let t = Instant::now();
        let r = view(&mut c, &p, page()).await;
        let ms = t.elapsed().as_millis();
        let t = Instant::now();
        let j = serde_json::to_string(&r).unwrap().len();
        println!("{e:?}\ttabla pesada\t{ms} ms, {} MB a la pantalla en {} ms", j / 1_000_000, t.elapsed().as_millis());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn archivos() {
    let Some(d) = dir() else { return };
    for (e, cfg, db) in engines(&d, true) {
        let mut c = Conn::open(&cfg, "", &db).await.unwrap();
        let s = tr(e, &db, "grande").schema;
        let (f, csv) = (d.join(format!("{e:?}.sql")), d.join(format!("{e:?}.csv")));
        let only = [(s, "grande".to_string())];
        let t = Instant::now();
        io::dump(&mut c, &db, &f, &only, true, true).await.unwrap();
        println!("{e:?}\texportar SQL\t{} ms, {} MB, memoria {:?}", t.elapsed().as_millis(), std::fs::metadata(&f).unwrap().len() / 1_000_000, mem());
        let t = Instant::now();
        io::export_query(&mut c, "select * from grande", &csv, "csv", "grande", &Default::default()).await.unwrap();
        println!("{e:?}\texportar CSV\t{} ms, {} MB, memoria {:?}", t.elapsed().as_millis(), std::fs::metadata(&csv).unwrap().len() / 1_000_000, mem());
    }
}

/// Necesita los archivos que deja `archivos`.
#[tokio::test(flavor = "multi_thread")]
async fn importar() {
    let Some(d) = dir() else { return };
    for (e, mut cfg, _) in engines(&d, true) {
        let db = if e == Engine::Sqlite {
            cfg.database = d.join("destino.db").to_str().unwrap().into();
            std::fs::write(&cfg.database, "").unwrap();
            "main"
        } else {
            let mut c = Conn::open(&cfg, "", "").await.unwrap();
            c.exec("drop database if exists tienda_carga_dst").await.unwrap();
            c.exec("create database tienda_carga_dst").await.unwrap();
            "tienda_carga_dst"
        };
        let mut c = Conn::open(&cfg, "", db).await.unwrap();
        let t = Instant::now();
        let r = io::run_file(&mut c, &d.join(format!("{e:?}.sql"))).await.unwrap();
        println!("{e:?}\timportar SQL\t{} ms, {} sentencias, {:?}, memoria {:?}", t.elapsed().as_millis(), r.done, r.error, mem());
        // Las primeras 100.000 filas del CSV, sin la clave
        let small = d.join("trozo.csv");
        let head: Vec<String> = std::io::BufRead::lines(std::io::BufReader::new(std::fs::File::open(d.join(format!("{e:?}.csv"))).unwrap())).take(100_001).map(|l| l.unwrap()).collect();
        std::fs::write(&small, head.join("\n")).unwrap();
        let map: Vec<String> = ["", "nombre", "correo", "ciudad", "importe", "creado", "nota", "activo"].map(String::from).into();
        let t = Instant::now();
        let n = io::import_csv(&mut c, &tr(e, db, "grande"), &small, &map, true).await.unwrap();
        println!("{e:?}\timportar CSV\t{} ms, {n} filas, memoria {:?}", t.elapsed().as_millis(), mem());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn quinientas() {
    let Some(d) = dir() else { return };
    for (e, cfg, db) in engines(&d, false) {
        let mut c = Conn::open(&cfg, "", &db).await.unwrap();
        let t = Instant::now();
        assert_eq!(schema::objects(&mut c, &db).await.unwrap().len(), 500);
        show(e, "lista de 500", t);
        let t = Instant::now();
        schema::table(&mut c, &tr(e, &db, "t_200")).await.unwrap();
        show(e, "una tabla de 500", t);
        let t = Instant::now();
        schema::tables(&mut c, &db).await.unwrap();
        show(e, "catálogo entero", t);
        let f = d.join("est.sql");
        let t = Instant::now();
        io::dump(&mut c, &db, &f, &[], false, true).await.unwrap();
        show(e, "exportar estructura", t);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lejos() {
    let Some(d) = dir() else { return };
    for (e, cfg, db) in engines(&d, false).into_iter().take(2) {
        let p = Proxy::start(cfg.port, 80).await;
        let cfg = Config { port: p.port, ..cfg };
        let trips = |what: &str, t: Instant| println!("{e:?}\t{what}\t{} ms, {} viajes, {} conexiones", t.elapsed().as_millis(), p.trips.swap(0, Relaxed), p.opened.swap(0, Relaxed));
        let t = Instant::now();
        let ses = Session::new(cfg, String::new());
        let slot = ses.slot("meta").await;
        let mut g = ses.ready(&slot, &db).await.unwrap();
        trips("conectar", t);
        let c = &mut g.as_mut().unwrap().0;
        let t = Instant::now();
        schema::objects(c, &db).await.unwrap();
        trips("lista", t);
        let r = tr(e, &db, "t_200");
        let t = Instant::now();
        let i = schema::table(c, &r).await.unwrap();
        trips("ficha de tabla", t);
        let t = Instant::now();
        view_far(c, &r, &i).await;
        trips("ver filas", t);
        let t = Instant::now();
        let ch = |n: i32| ddl::RowChange::Insert { set: vec![("nombre".into(), Cell::Text(format!("n{n}")))] };
        apply_rows(c, &r, &(0..10).map(ch).collect::<Vec<_>>()).await.unwrap();
        trips("guardar 10 filas", t);
        let t = Instant::now();
        io::dump(c, &db, &d.join("lejos.sql"), &(0..40).map(|i| (r.schema.clone(), format!("t_{i:03}"))).collect::<Vec<_>>(), true, true).await.unwrap();
        trips("exportar 40 tablas", t);
    }
}

async fn view_far(c: &mut Conn, r: &TableRef, i: &TableInfo) {
    c.run(&browse_sql(c.engine(), r, &i.columns, &i.key, &Browse { limit: 500, ..Default::default() }).0, 500).await.unwrap();
}

/// Volcados hechos con mysqldump, mariadb-dump, pg_dump y sqlite3 (carpeta `vol`), sobre bases con nombre distinto al suyo.
#[tokio::test(flavor = "multi_thread")]
async fn volcados() {
    let Some(d) = dir() else { return };
    let mut l: Vec<_> = std::fs::read_dir(d.join("vol")).unwrap().map(|x| x.unwrap().path()).filter(|p| p.file_stem().unwrap().to_str().unwrap().contains('_')).collect();
    l.sort();
    for f in l {
        let n = f.file_name().unwrap().to_str().unwrap().to_string();
        println!("{n}\t{:?}", import::info(&f));
        let mut cfg = Config { host: "127.0.0.1".into(), ..Default::default() };
        let mut to = vec![];
        match &n[..2] {
            "my" | "ma" => to.extend([(Engine::Mysql, 33999, "root"), (Engine::Mysql, 33998, "root")]),
            "pg" => to.push((Engine::Postgres, 54999, "postgres")),
            _ => to.push((Engine::Sqlite, 0, "")),
        }
        for (e, port, user) in to {
            (cfg.engine, cfg.port, cfg.user) = (e, port, user.into());
            let mut db = "tienda_carga_v";
            if e == Engine::Sqlite {
                db = "main";
                cfg.database = d.join("vol.db").to_str().unwrap().into();
                std::fs::write(&cfg.database, "").unwrap();
            } else {
                let mut c = Conn::open(&cfg, "", "").await.unwrap();
                c.exec("drop database if exists tienda_carga_v").await.unwrap();
                c.exec("create database tienda_carga_v").await.unwrap();
            }
            let mut c = Conn::open(&cfg, "", db).await.unwrap();
            let r = match import::run(&mut c, &f, db, |_, _, _| {}).await {
                Ok(r) => r,
                Err(m) => { println!("  {port} {m}"); continue }
            };
            println!("  {port} {} sentencias, {:?}, {:?}", r.done, r.error, r.notes);
            let sum = match e {
                Engine::Mysql => "select concat_ws(' ', count(*), sum(crc32(concat(titulo, hex(foto), precio, doble, json_unquote(json_extract(extra,'$.a')))))) from prod union all select group_concat(hex(nombre) order by id) from cat",
                Engine::Postgres => "select concat_ws(' ', count(*), md5(string_agg(p::text, '' order by id))) from ventas.prod p union all select md5(string_agg(nombre, '|' order by id)) from public.cat",
                Engine::Sqlite => "select count(*) || sum(p) || group_concat(hex(foto), '') from prod where id < 9 union all select group_concat(hex(nombre)) from cat",
            };
            match c.texts(sum).await { Ok(v) => println!("  {}", v.iter().map(|r| r[0].clone().unwrap_or_default().chars().take(150).collect::<String>()).collect::<Vec<_>>().join(" | ")), Err(m) => println!("  {m}") }
        }
    }
}

/// Cortes y cuelgues con el servidor detrás de un intermediario.
#[tokio::test(flavor = "multi_thread")]
async fn cortes() {
    let Some(d) = dir() else { return };
    for (e, cfg, db) in engines(&d, true).into_iter().take(2) {
        let p = Proxy::start(cfg.port, 20).await;
        let ses = Arc::new(Session::new(Config { port: p.port, ..cfg }, String::new()));
        let slot = ses.slot("t").await;
        let nap = if e == Engine::Mysql { "select sleep(30)" } else { "select pg_sleep(30)" };
        let run = |sql: &'static str| {
            let (ses, slot, db) = (ses.clone(), slot.clone(), db.clone());
            tokio::spawn(async move {
                let mut g = ses.ready(&slot, &db).await?;
                g.as_mut().unwrap().0.run(sql, 9).await.map(|r| r.rows.len())
            })
        };
        assert_eq!(run("select 1").await.unwrap(), Ok(1));
        // Corte a mitad de una consulta: error claro y la siguiente vuelve a conectar
        let t = Instant::now();
        let h = run(nap);
        tokio::time::sleep(Duration::from_millis(400)).await;
        p.cut();
        let m = h.await.unwrap().unwrap_err();
        assert!(db::lost(&m), "{m}");
        assert_eq!(run("select 2").await.unwrap(), Ok(1));
        println!("{e:?}\tcorte\t{} ms: {m}", t.elapsed().as_millis());
        // Corte estando ociosa, con una transacción abierta
        assert_eq!(run("begin").await.unwrap(), Ok(0));
        p.cut();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let m = run("select 3").await.unwrap().unwrap_err();
        println!("{e:?}\tcorte con transacción\t{m}");
        assert_eq!(run("select 4").await.unwrap(), Ok(1));
        // Detener una consulta normal
        let t = Instant::now();
        let h = run(nap);
        tokio::time::sleep(Duration::from_millis(400)).await;
        ses.cancel("t").await.unwrap();
        println!("{e:?}\tdetener\t{} ms: {:?}", t.elapsed().as_millis() - 400, h.await.unwrap());
        assert_eq!(run("select 5").await.unwrap(), Ok(1));
        // El servidor deja de contestar: «Detener» no se queda esperando
        p.hung.store(true, Relaxed);
        let h = run("select 6");
        tokio::time::sleep(Duration::from_millis(400)).await;
        let t = Instant::now();
        ses.cancel("t").await.unwrap();
        let m = h.await.unwrap().unwrap_err();
        println!("{e:?}\tdetener colgado\t{} ms: {m}", t.elapsed().as_millis());
        let t = Instant::now();
        let m = run("select 7").await.unwrap().unwrap_err();
        println!("{e:?}\tconectar colgado\t{} ms: {m}", t.elapsed().as_millis());
        p.hung.store(false, Relaxed);
        assert_eq!(run("select 8").await.unwrap(), Ok(1));
    }
}

/// Copia entre bases del mismo motor y de SQLite a los servidores, y cancelar a mitad. Deja vacío el destino.
#[tokio::test(flavor = "multi_thread")]
async fn copiar() {
    let Some(d) = dir() else { return };
    let (lite_cfg, lite_db) = engines(&d, true).into_iter().nth(2).map(|x| (x.1, x.2)).unwrap();
    for (e, cfg, db) in engines(&d, true).into_iter().take(2) {
        for (from, src) in [(&cfg, &db), (&lite_cfg, &lite_db)] {
            let mut c = Conn::open(&cfg, "", "").await.unwrap();
            c.exec("drop database if exists tienda_carga_dst").await.unwrap();
            c.exec("create database tienda_carga_dst").await.unwrap();
            let mut a = Conn::open(from, "", src).await.unwrap();
            let mut b = Conn::open(&cfg, "", "tienda_carga_dst").await.unwrap();
            let o: transfer::Options = serde_json::from_value(serde_json::json!({ "only": [[tr(from.engine, src, "grande").schema, "grande"]], "structure": true, "data": true, "exists": "replace", "create": false, "dry": false })).unwrap();
            for stop in [true, false] {
                let t = Instant::now();
                let m = jobs::Meter::default();
                let say = |_: &str| {
                    if stop && m.step().rows > 200_000 { Err("Cancelado.".into()) } else { Ok(()) }
                };
                let r = transfer::copy(&mut compare::Side { db: src, c: &mut a }, &mut compare::Side { db: "tienda_carga_dst", c: &mut b }, &o, &std::env::temp_dir().join("castorsin-copias"), &m, &say).await;
                println!("{e:?} desde {:?}\t{}\t{} ms, {} filas, memoria {:?}", from.engine, if stop { "cancelar" } else { "copiar" }, t.elapsed().as_millis(), m.step().rows, mem());
                let left = schema::objects(&mut b, "tienda_carga_dst").await.unwrap().len();
                assert_eq!((r.is_err(), left), if stop { (true, 0) } else { (false, 1) }, "{:?}", r.err().map(|f| f.why));
            }
        }
    }
}
