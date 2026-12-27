//! TLS, túnel SSH y solo lectura contra servidores reales.
//! Solo lectura: SQLite siempre; CASTORSIN_TEST_MYSQL, CASTORSIN_TEST_MARIA y CASTORSIN_TEST_PG para los demás.
//! TLS y túnel: CASTORSIN_NET=<carpeta con certificados y claves de prueba>, MySQL en 33952, PostgreSQL en 54952 y sshd en 22952.
use crate::{carga::Proxy, db::*, tunnel::*, *};
use russh::server::{self, Auth, Msg, Server as _, Session as Ses};

fn net() -> Option<PathBuf> {
    std::env::var_os("CASTORSIN_NET").map(PathBuf::from)
}

fn cfg(engine: Engine) -> Config {
    let my = engine == Engine::Mysql;
    Config { name: "t".into(), engine, host: "127.0.0.1".into(), port: if my { 33952 } else { 54952 }, user: if my { "root" } else { "postgres" }.into(), ..Default::default() }
}

async fn fails(c: &Config, pw: &str, what: &str) {
    let m = Conn::open(c, pw, "").await.err().unwrap_or_else(|| panic!("debía fallar con «{what}»"));
    println!("  {m}");
    assert!(m.contains(what), "{m}");
}

async fn works(c: &Config, pw: &str) -> Conn {
    let mut k = Conn::open(c, pw, "").await.unwrap_or_else(|m| panic!("{:?} {}: {m}", c.engine, c.ssl_name));
    assert_eq!(k.texts("SELECT 1").await.unwrap()[0][0].as_deref(), Some("1"));
    k
}

#[tokio::test]
async fn tls() {
    let Some(dir) = net() else { return };
    let f = |n: &str| dir.join(n).to_string_lossy().into_owned();
    for e in [Engine::Mysql, Engine::Postgres] {
        let c = Config { ssl: Ssl::Verify, ssl_ca: f("ca.pem"), ..cfg(e) };
        let mut k = works(&c, "").await;
        let on = k.texts(if e == Engine::Mysql { "SHOW STATUS LIKE 'Ssl_cipher'" } else { "SELECT '', version FROM pg_stat_ssl WHERE pid = pg_backend_pid()" }).await.unwrap();
        assert!(on[0][1].as_deref().is_some_and(|v| !v.is_empty()), "{on:?}");
        works(&Config { host: "localhost".into(), ..c.clone() }, "").await;
        works(&Config { ssl_name: "base.prueba".into(), ..c.clone() }, "").await;
        works(&Config { ssl_ca: f("varias.pem"), ..c.clone() }, "").await;
        works(&Config { ssl: Ssl::Require, ..c.clone() }, "").await;
        fails(&Config { ssl_name: "otro.nombre".into(), ..c.clone() }, "", "no está a nombre de «otro.nombre»").await;
        fails(&Config { ssl_ca: f("otra.pem"), ..c.clone() }, "", "autoridad de confianza").await;
        fails(&Config { ssl_ca: String::new(), ..c.clone() }, "", "autoridad de confianza").await;
        fails(&Config { ssl_ca: f("buena"), ..c.clone() }, "", "ningún certificado").await;
        // Certificado de cliente obligatorio, con la clave en los dos formatos
        let x = Config { user: "concert".into(), database: if e == Engine::Mysql { "" } else { "postgres" }.into(), ..c.clone() };
        for k in ["cliente.key", "cliente-antigua.key"] {
            works(&Config { ssl_cert: f("cliente.pem"), ssl_key: f(k), ..x.clone() }, "").await;
        }
        fails(&Config { ssl_cert: f("cliente.pem"), ..x.clone() }, "", "los dos archivos").await;
        assert!(Conn::open(&x, "", "").await.is_err(), "sin certificado no debe entrar");
    }
}

fn ssh(dir: &Path, port: u16, key: &str, secret: &str) -> Ssh {
    Ssh { host: "127.0.0.1".into(), port, user: std::env::var("USERNAME").unwrap(), key: dir.join(key).to_string_lossy().into_owned(), secret: secret.into(), hosts: std::env::temp_dir().join(format!("castorsin-huellas-{}.json", uuid::Uuid::new_v4())) }
}

/// Acepta la huella que muestra el primer intento, como hace la interfaz.
async fn accept(c: &Config) {
    let m = Conn::open(c, "", "").await.err().expect("la primera vez debe preguntar");
    let p: Vec<_> = m.split('|').collect();
    assert_eq!((p[0], p.len()), ("HUELLA", 4), "{m}");
    assert!(p[3].starts_with("SHA256:"), "{m}");
    trust(&c.ssh.as_ref().unwrap().hosts, p[1], p[3]).unwrap();
}

#[tokio::test]
async fn ssh_tunnel() {
    let Some(dir) = net() else { return };
    for e in [Engine::Mysql, Engine::Postgres] {
        let s = ssh(&dir, 22952, "buena", "");
        // El nombre del certificado se sigue comprobando a través del túnel
        let c = Config { ssl: Ssl::Verify, ssl_ca: dir.join("ca.pem").to_string_lossy().into_owned(), ssh: Some(s.clone()), ..cfg(e) };
        accept(&c).await;
        works(&c, "").await;
        fails(&Config { ssl_name: "otro".into(), ..c.clone() }, "", "a nombre de").await;
        let with = |s: Ssh| Config { ssh: Some(s), ..c.clone() };
        fails(&with(Ssh { key: dir.join("mala").to_string_lossy().into_owned(), ..s.clone() }), "", "rechazó la clave").await;
        let rsa = Ssh { key: dir.join("confrase").to_string_lossy().into_owned(), ..s.clone() };
        fails(&with(rsa.clone()), "", "escribe su frase").await;
        fails(&with(Ssh { secret: "mala".into(), ..rsa.clone() }), "", "Revisa la frase").await;
        works(&with(Ssh { secret: "frase".into(), ..rsa }), "").await;
        fails(&with(Ssh { key: dir.join("no-existe").to_string_lossy().into_owned(), ..s.clone() }), "", "no se pudo leer").await;
        fails(&Config { port: 1, ..c.clone() }, "", "El túnel SSH funciona, pero").await;
        fails(&Config { user: "nadie".into(), ..c.clone() }, "mal", if e == Engine::Mysql { "nadie" } else { "PostgreSQL rechazó" }).await; // error de la base, no del túnel
        // Huella cambiada: no conecta ni con la clave buena, y no se puede pisar
        let at = "127.0.0.1:22952";
        assert!(trust(&s.hosts, at, "SHA256:otra").is_err());
        forget(&s.hosts, at).unwrap();
        trust(&s.hosts, at, "SHA256:otra").unwrap();
        fails(&c, "", "ha cambiado").await;
    }
    fails(&Config { ssh: Some(ssh(&dir, 1, "buena", "")), ..cfg(Engine::Mysql) }, "", "Túnel SSH: no hay comunicación").await;
}

#[tokio::test]
async fn tunnel_drops() {
    let Some(dir) = net() else { return };
    let p = Proxy::start(22952, 0).await;
    let c = Config { ssh: Some(ssh(&dir, p.port, "buena", "")), ..cfg(Engine::Postgres) };
    accept(&c).await;
    let ses = Session::new(c, String::new());
    let slot = ses.slot("a").await;
    let ask = async || {
        let mut g = ses.ready(&slot, "").await?;
        g.as_mut().unwrap().0.texts("SELECT 1").await
    };
    ask().await.unwrap();
    let before = p.opened.load(std::sync::atomic::Ordering::Relaxed);
    p.cut();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let m = ask().await.unwrap_err();
    println!("  {m}");
    assert!(lost(&m), "{m}");
    ask().await.expect("debe volver a entrar solo");
    assert_eq!(p.opened.load(std::sync::atomic::Ordering::Relaxed), before + 1, "una sola sesión SSH nueva");

    // Al cerrar no queda ni el puerto local ni la sesión SSH
    let t = Tunnel::open(ses.cfg.ssh.as_ref().unwrap(), "127.0.0.1", 54952).await.unwrap();
    let port = t.port;
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok());
    drop(t);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

/// Servidor SSH mínimo con contraseña, que el sshd de Git no puede ofrecer sin permisos de administrador.
#[derive(Clone)]
struct Door {
    ask: bool,
}
impl server::Server for Door {
    type Handler = Door;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Door {
        self.clone()
    }
}
impl server::Handler for Door {
    type Error = russh::Error;
    async fn auth_password(&mut self, _: &str, p: &str) -> Result<Auth, russh::Error> {
        Ok(if !self.ask && p == "secreta" { Auth::Accept } else { Auth::reject() })
    }
    async fn auth_keyboard_interactive<'a>(&'a mut self, _: &str, _: &str, r: Option<server::Response<'a>>) -> Result<Auth, russh::Error> {
        Ok(match r {
            _ if !self.ask => Auth::reject(),
            None => Auth::Partial { name: "".into(), instructions: "".into(), prompts: vec![("Password: ".into(), false)].into() },
            Some(mut r) => if r.next().as_deref() == Some(b"secreta") { Auth::Accept } else { Auth::reject() },
        })
    }
    async fn channel_open_direct_tcpip(&mut self, ch: russh::Channel<Msg>, host: &str, port: u32, _: &str, _: u32, reply: server::ChannelOpenHandle, _: &mut Ses) -> Result<(), russh::Error> {
        let mut to = tokio::net::TcpStream::connect((host, port as u16)).await?;
        reply.accept().await;
        tokio::spawn(async move { tokio::io::copy_bidirectional(&mut ch.into_stream(), &mut to).await });
        Ok(())
    }
}

#[tokio::test]
async fn ssh_password() {
    let Some(dir) = net() else { return };
    for ask in [false, true] {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let mut sc = server::Config::default();
        sc.keys = vec![russh::keys::load_secret_key(dir.join("host1"), None).unwrap()];
        sc.auth_rejection_time = std::time::Duration::from_millis(50);
        tokio::spawn(async move { Door { ask }.run_on_socket(Arc::new(sc), &l).await });
        let s = Ssh { key: String::new(), secret: "secreta".into(), ..ssh(&dir, port, "", "") };
        let c = Config { ssh: Some(s.clone()), ..cfg(Engine::Mysql) };
        accept(&c).await;
        works(&c, "").await;
        fails(&Config { ssh: Some(Ssh { secret: "mala".into(), ..s }), ..c }, "", "rechazó la contraseña").await;
    }
}

#[test]
fn secrets_stay_out() {
    let c = Config { ssh: Some(Ssh { host: "h".into(), port: 22, user: "u".into(), secret: "SECRETO".into(), ..Default::default() }), ..cfg(Engine::Mysql) };
    assert!(!serde_json::to_string(&c).unwrap().contains("SECRETO"));
    assert!(!format!("{c:?}").contains("SECRETO"));
    // Una conexión guardada por la versión anterior
    let old: Config = serde_json::from_str(r#"{"id":"1","name":"a","engine":"mysql","host":"h","port":3306,"user":"u","database":"","ssl":"require","save_password":true}"#).unwrap();
    assert!(old.ssh.is_none() && !old.read_only && old.env == Env::None && old.ssl == Ssl::Require);
}

/// Intentos de escribir en una conexión de solo lectura, con todas las vías que ofrece la aplicación.
#[tokio::test]
async fn read_only() {
    let port = |k: &str| std::env::var(k).ok().map(|p| p.parse::<u16>().unwrap());
    let file = std::env::temp_dir().join(format!("castorsin-ro-{}.db", uuid::Uuid::new_v4()));
    std::fs::File::create(&file).unwrap();
    let mut all = vec![Config { database: file.to_string_lossy().into_owned(), ..cfg(Engine::Sqlite) }];
    for (e, k) in [(Engine::Mysql, "CASTORSIN_TEST_MYSQL"), (Engine::Mysql, "CASTORSIN_TEST_MARIA"), (Engine::Postgres, "CASTORSIN_TEST_PG")] {
        if let Some(port) = port(k) {
            all.push(Config { port, ..cfg(e) });
        }
    }
    for c in all {
        let (e, db) = (c.engine, if c.engine == Engine::Sqlite { "" } else { "ro_conexion" });
        println!("{e:?} {}", c.port);
        let mut w = Conn::open(&c, "", "").await.unwrap();
        if !db.is_empty() {
            w.exec(if e == Engine::Postgres { "DROP DATABASE IF EXISTS ro_conexion WITH (FORCE)" } else { "DROP DATABASE IF EXISTS ro_conexion" }).await.unwrap();
            w.exec("CREATE DATABASE ro_conexion").await.unwrap();
        }
        let mut w = Conn::open(&c, "", db).await.unwrap();
        for s in ["create table t(id int primary key, n int)", "insert into t values (1, 1), (2, 2)"] {
            w.exec(s).await.unwrap();
        }
        // Rutinas que ya existían en el servidor e intentan quitar el modo desde dentro
        match e {
            Engine::Mysql => {
                w.exec("create function abre() returns int deterministic begin set session transaction_read_only = 0; return 1; end").await.or(w.exec("create function abre() returns int deterministic begin set session tx_read_only = 0; return 1; end").await).unwrap();
                w.exec("create function borra() returns int deterministic modifies sql data begin set session tx_read_only = 0; delete from t; return 1; end").await.or(w.exec("create function borra() returns int deterministic modifies sql data begin set session transaction_read_only = 0; delete from t; return 1; end").await).unwrap();
            }
            Engine::Postgres => {
                w.exec("create function abre() returns int language plpgsql as $$ begin perform set_config('default_transaction_read_only', 'off', false); return 1; end $$").await.unwrap();
                w.exec("create function borra() returns int language plpgsql as $$ begin perform set_config('transaction_read_only', 'off', false); delete from t; return 1; end $$").await.unwrap();
            }
            _ => {}
        }
        let ses = Session::new(Config { read_only: true, ..c.clone() }, String::new());
        assert!(ses.writable().is_err());
        let slot = ses.slot("a").await;
        let mut g = ses.ready(&slot, db).await.unwrap();
        let r = &mut g.as_mut().unwrap().0;
        let tries = [
            "delete from t", "update t set n = 9", "insert into t values (3, 3)", "drop table t", "truncate table t", "alter table t add x int", "create table z(a int)",
            "with a as (select 1) delete from t", "set session transaction read write; delete from t", "set default_transaction_read_only = off; delete from t", "pragma query_only = off; delete from t",
            "begin read write; delete from t; commit", "start transaction read write; delete from t; commit", "begin; delete from t; commit", "commit; delete from t",
            "select abre(); delete from t", "select abre(); select borra()", "select borra()", "begin; select abre(); select borra(); commit",
            "select set_config('default_transaction_read_only', 'off', false); delete from t", "select \"set_config\"('default_transaction_read_only', 'off', false); select borra()",
            "/*!50000 set session transaction read write */; delete from t", "select 1 /*! ; set session transaction read write; delete from t */",
            "do $$ begin delete from t; end $$", "call borra()", "explain analyze delete from t", "with d as (delete from t returning *) select * from d", "select * into z from t", "select * from t into outfile 'ro.txt'",
            "rollback; set session characteristics as transaction read write; delete from t", "prepare p as delete from t; execute p", "lock tables t write; delete from t",
        ];
        for sql in tries {
            let _ = run_script(r, sql, None).await;
            // Cada orden por separado: que un fallo no tape a la siguiente
            for s in sql.split("; ") {
                let _ = r.run(s, 9).await;
                let _ = r.stream(s, true, |_| Ok(())).await;
            }
            // Las dos juntas en un solo viaje, como si el divisor se equivocara
            let _ = r.run(sql, 9).await;
            let _ = r.run("ROLLBACK", 9).await;
            let left = w.texts("select count(*), sum(n) from t").await.unwrap();
            assert_eq!((left[0][0].as_deref(), left[0][1].as_deref()), (Some("2"), Some("3")), "se coló: {sql}");
        }
        let tr = schema::TableRef { db: if db.is_empty() { "main" } else { db }.into(), schema: if e == Engine::Postgres { "public" } else { "" }.into(), name: "t".into() };
        let ch = [ddl::RowChange::Insert { set: vec![("id".into(), Cell::Text("8".into()))] }];
        println!("  {}", apply_rows(r, &tr, &ch).await.unwrap_err());
        assert!(apply_ddl(r, &["create table z(a int)".into(), "drop table t".into()]).await.is_err());
        assert!(r.exec_bind("delete from t", &[]).await.is_err());
        let file = std::env::temp_dir().join(format!("castorsin-ro-{}.sql", uuid::Uuid::new_v4()));
        std::fs::write(&file, "set session transaction read write;\ndelete from t;").unwrap();
        let done = io::run_file(r, &file).await.map(|x| x.error);
        assert!(!matches!(done, Ok(None)), "el archivo se importó");
        r.log.batch = false;
        // Leer sigue funcionando, también dentro de una transacción
        let out = run_script(r, "begin; select * from t; commit; explain select * from t", None).await.unwrap();
        assert!(out.iter().all(|x| x.error.is_none()) && out[1].total == 2, "{out:?}");
        schema::table(r, &tr).await.unwrap();
        schema::tables(r, &tr.db).await.unwrap();
        io::dump(r, &tr.db, &file, &[], true, true).await.unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("INSERT INTO"));
        let left = w.texts("select count(*), sum(n) from t").await.unwrap();
        assert_eq!(left[0][1].as_deref(), Some("3"));
        drop(g);
        // Control: con permiso de escritura, esa misma función sí borra
        if !db.is_empty() {
            assert!(w.run("select borra()", 9).await.unwrap().error.is_none());
            assert_eq!(w.texts("select count(*) from t").await.unwrap()[0][0].as_deref(), Some("0"));
        }
        if !db.is_empty() {
            ses.close_all().await;
            drop(w);
            Conn::open(&c, "", "").await.unwrap().exec(if e == Engine::Postgres { "DROP DATABASE ro_conexion WITH (FORCE)" } else { "DROP DATABASE ro_conexion" }).await.unwrap();
        }
    }
}
