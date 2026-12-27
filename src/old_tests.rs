//! Servidores viejos de verdad: CASTORSIN_TEST_OLD="mysql:33955,postgres:54992" (puertos locales, usuario sin contraseña).
use crate::{compare::Side, db::*, ddl::Change, schema::{Column, TableRef}, tests::{all, alter, cancels, cfg, compares, tour, ROWS_A, ROWS_B}, *};

fn servers() -> Vec<Config> {
    let v = std::env::var("CASTORSIN_TEST_OLD").unwrap_or_default();
    v.split(',').filter_map(|s| s.split_once(':')).map(|(e, p)| {
        let (e, u) = if e == "mysql" { (Engine::Mysql, "root") } else { (Engine::Postgres, "postgres") };
        cfg(e, p.parse().unwrap(), u, "")
    }).collect()
}

async fn fresh(c: &Config, names: &[&str]) {
    let mut k = Conn::open(c, "", "").await.unwrap();
    for n in names {
        k.exec(&format!("drop database if exists {n}")).await.unwrap();
        k.exec(&format!("create database {n}{}", if c.engine == Engine::Mysql { " character set utf8mb4" } else { "" })).await.unwrap();
    }
}

macro_rules! each {
    ($name:ident, $c:ident, $body:block) => {
        #[tokio::test]
        async fn $name() {
            for $c in servers() {
                println!("== {:?} {}", $c.engine, $c.port);
                Box::pin(async { $body }).await;
            }
        }
    };
}

each!(old_tour, c, {
    fresh(&c, &["v_a", "v_b"]).await;
    let my = [
        "create table autor(id bigint primary key auto_increment, nombre varchar(60) comment 'el \\'nombre\\'', foto varbinary(20), bits bit(4) default b'101', d date default '2020-01-02', ts timestamp default current_timestamp on update current_timestamp, e enum('a','b') default 'a') engine=InnoDB",
        "create table libro(id int primary key, autor_id bigint, precio decimal(10,2), titulo text, constraint fk_l foreign key (autor_id) references autor(id) on delete cascade) engine=InnoDB",
        "insert into autor(id,nombre) values (1,'Ana'),(2,'Lu\\\\is\n')", "insert into libro values (1,1,10.50,'A'),(2,1,0.1,'B'),(3,2,null,null)",
        "create view a_primera as select id from libro", "create view v_autor as select a.id, a.nombre from autor a join a_primera p on p.id = a.id",
        "create procedure p(in x int) begin update libro set titulo = 'p' where id = x; end", "create function f(x int) returns int deterministic return x * 2",
        "create trigger tr before insert on libro for each row set new.precio = coalesce(new.precio, 1)",
    ];
    let pg = [
        "create type animo as enum ('feliz','triste')", "create sequence suelta start 5 increment 2", "select nextval('suelta')",
        "create table autor(id bigint primary key, nombre varchar(60), foto bytea, e animo default 'feliz', tags int[] default '{1,2}', ok bool default true, ts timestamptz default now(), n numeric(12,3))",
        "create table libro(id serial primary key, autor_id bigint constraint fk_l references autor(id) on delete cascade, titulo text check (titulo <> 'z'))",
        "insert into autor(id,nombre,n) values (1,'Ana',1.5),(2,E'Lu\\\\is\\n',null)", "insert into libro(autor_id,titulo) values (1,'A'),(1,'B'),(2,null)",
        "create index ix_l on libro (lower(titulo))", "create view v_autor as select id, nombre from autor", "create view a_segunda as select * from v_autor",
        "create function f(x int) returns int language sql immutable as 'select $1 * 2'",
        "create function g() returns trigger language plpgsql as $$ begin return new; end $$", "create trigger tr before insert on libro for each row execute procedure g()",
    ];
    let (ddl, sch, slow) = if c.engine == Engine::Mysql { (&my[..], "", "select benchmark(900000000, sha2('a',512))") } else { (&pg[..], "public", "select pg_sleep(30)") };
    tour(Session::new(c.clone(), String::new()), "v_a", "v_b", ddl, sch).await;
    cancels(Session::new(c.clone(), String::new()), "", slow).await;

    // Autocompletar, rutinas, analizar y campo autoincremental nuevo
    let ses = Session::new(c.clone(), String::new());
    let slot = ses.slot("x").await;
    let mut g = ses.ready(&slot, "v_a").await.unwrap();
    let k = &mut g.as_mut().unwrap().0;
    let t = serde_json::to_string(&complete::catalog(k, "v_a").await.unwrap()).unwrap();
    assert!(t.contains("libro") && t.contains("[\"autor_id\"]") && t.contains("[\"id\"]"), "{t}");
    let r = routines::list(k).await.unwrap();
    assert!(r.list.iter().any(|r| r.name.starts_with('f')), "{:?}", r.list);
    for measure in [false, true] {
        match explain::analyze(k, "v_a", "select * from libro l join autor a on a.id = l.autor_id where l.titulo = 'A'", None, measure).await {
            Ok(x) => println!("   plan {measure}: {}", &serde_json::to_string(&x).unwrap()[..90]),
            Err(m) => { println!("   plan {measure}: {m}"); assert!(m.contains("hace falta"), "{m}") }
        }
    }
    let tr = TableRef { db: "v_a".into(), schema: sch.into(), name: "sola".into() };
    alter(k, Change::CreateTable { table: tr.clone(), columns: vec![Column { name: "id".into(), ty: "bigint".into(), auto: true, pk: true, ..Default::default() }, Column { name: "n".into(), ty: "integer".into(), nullable: true, ..Default::default() }], fks: vec![] }).await;
    all(k, &["insert into sola(n) values (7)", "insert into sola(n) values (8)"]).await;
    assert_eq!(k.texts("select max(id) from sola").await.unwrap()[0][0].as_deref(), Some("2"));
});

each!(old_compare, c, {
    fresh(&c, &["v_c", "v_d"]).await;
    let (mut a, mut b) = (Conn::open(&c, "", "v_c").await.unwrap(), Conn::open(&c, "", "v_d").await.unwrap());
    if c.engine == Engine::Mysql {
        all(&mut a, &[
            "create table cliente(id int primary key auto_increment, nombre varchar(60) comment 'a', correo varchar(80) not null unique, saldo decimal(10,2), alta timestamp not null default current_timestamp, zona varchar(9) not null default 'n') comment='c'",
            "create table pedido(id int primary key, cliente_id int, total double, constraint fk_p foreign key (cliente_id) references cliente(id) on delete cascade)",
            "create table sinclave(x int, y text)", "create table nueva(a int, b varbinary(9), primary key(a, b), key ix (b))",
            "create view a1 as select id, saldo from cliente", "create view v as select id from a1",
            "create trigger tr after insert on pedido for each row begin update cliente set zona = 'T' where id = new.cliente_id; end",
            ROWS_A, "insert into pedido values (1,1,0.1),(2,5,2.5)", "update cliente set zona='n', alta='2020-01-01'",
            "insert into sinclave values (1,'a'),(1,'a'),(null,null)", "insert into nueva values (1,0x00ff27),(1,0x5c)",
        ]).await;
        all(&mut b, &[
            "create table cliente(id int primary key auto_increment, nombre varchar(40), correo varchar(80) unique, vieja int, key kv (vieja))",
            "create table pedido(id int primary key, cliente_id int, total double, constraint fk_x foreign key (cliente_id) references cliente(id))",
            "create table sinclave(x int, y text)", "create table vieja(q int, c int, constraint fk_v foreign key (c) references cliente(id))",
            "create view v as select id, vieja from cliente", "create view sobra as select id from cliente",
            ROWS_B, "insert into pedido values (1,9,1),(7,1,1)", "insert into sinclave values (1,'a'),(8,'b')",
        ]).await;
    } else {
        all(&mut a, &[
            "create type animo as enum ('feliz','gris','triste')",
            "create table cliente(id serial primary key, nombre text, correo varchar(80) not null constraint uq unique deferrable, saldo numeric(10,2), alta timestamptz not null default now(), e animo default 'gris', tags text[] not null default '{}', zona varchar(9) not null)",
            "comment on column cliente.nombre is 'el nombre'",
            "create table pedido(id int primary key, cliente_id int constraint fk_p references cliente(id) on delete cascade, total float8)",
            "create table sinclave(x int, y text)", "create table nueva(a int, b bytea, primary key(a, b))", "create index ix on nueva (lower(a::text)) where a > 0",
            "create view v0 as select id, saldo from cliente", "create view v as select id from v0",
            &ROWS_A.replace("saldo)", "saldo, zona)").replace("),(", ",'n'),(").replace("',5)", "',5,'n')"),
            "insert into pedido values (1,1,0.1),(2,5,2.5)", "update cliente set alta='2020-01-01'",
            "insert into sinclave values (1,'a'),(1,'a'),(null,null)", "insert into nueva values (1,'\\x00ff27'),(1,'\\x5c')",
        ]).await;
        all(&mut b, &[
            "create type animo as enum ('feliz','triste')",
            "create table cliente(id serial primary key, nombre varchar(40), correo varchar(80) constraint uq unique deferrable, vieja int)",
            "create table pedido(id int primary key, cliente_id int constraint fk_x references cliente(id) on delete cascade, total float8)",
            "create table sinclave(x int, y text)", "create table vieja(q int, c int references cliente(id))",
            "create view v as select id, nombre from cliente", "create view sobra as select nombre from cliente", "create view v0 as select id, nombre from cliente",
            ROWS_B, "insert into pedido values (1,9,1),(7,1,1)", "insert into sinclave values (1,'a'),(8,'b')",
        ]).await;
    }
    // Guardar una versión y ver que nada cambió
    let dir = std::env::temp_dir().join(format!("beavon-old-{}", c.port));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    compares(&mut a, "v_c", &mut b, "v_d", &dir).await;
    versions::snapshot(&dir, &mut Side { db: "v_c", c: &mut a }, "x", "", false).await.unwrap().unwrap();
    assert!(versions::snapshot(&dir, &mut Side { db: "v_c", c: &mut a }, "y", "", true).await.unwrap().is_none());
    let _ = std::fs::remove_dir_all(&dir);
});

each!(old_read_only, c, {
    fresh(&c, &["v_ro"]).await;
    let mut w = Conn::open(&c, "", "v_ro").await.unwrap();
    all(&mut w, &["create table t(id int primary key)", "insert into t values (1)"]).await;
    w.exec(if c.engine == Engine::Mysql { "create function borra() returns int deterministic modifies sql data begin delete from t; return 1; end" } else { "create function borra() returns int language plpgsql as $$ begin delete from t; return 1; end $$" }).await.unwrap();
    let mut r = Conn::open(&Config { read_only: true, ..c.clone() }, "", "v_ro").await.unwrap();
    assert_eq!(r.run("select count(*) from t", 9).await.unwrap().rows.len(), 1);
    schema::table(&mut r, &TableRef { db: "v_ro".into(), schema: if c.engine == Engine::Mysql { "" } else { "public" }.into(), name: "t".into() }).await.unwrap();
    for s in ["delete from t", "select borra()", "select BORRA ()", "drop table t", "select `borra`()", "select 1; delete from t", "select v_ro.borra()"] {
        assert!(r.run(s, 9).await.map(|x| x.error.is_some()).unwrap_or(true), "pasó: {s}");
    }
    assert_eq!(w.texts("select count(*) from t").await.unwrap()[0][0].as_deref(), Some("1"));
});

// De un servidor moderno (CASTORSIN_TEST_MYSQL y CASTORSIN_TEST_PG) y de SQLite a uno viejo.
each!(old_from_new, c, {
    let port = |k: &str| std::env::var(k).ok().and_then(|p| p.parse::<u16>().ok());
    let file = std::env::temp_dir().join(format!("beavon-new-{}.db", c.port));
    let _ = std::fs::remove_file(&file);
    create_sqlite(file.clone()).unwrap();
    let src = format!("v_n{}", c.port);
    let mut from = vec![(cfg(Engine::Sqlite, 0, "", file.to_str().unwrap()), "main")];
    from.extend(port("CASTORSIN_TEST_MYSQL").map(|p| (cfg(Engine::Mysql, p, "root", ""), &*src)));
    from.extend(port("CASTORSIN_TEST_PG").map(|p| (cfg(Engine::Postgres, p, "postgres", ""), &*src)));
    for (n, db) in from {
        println!("   desde {:?}", n.engine);
        if db != "main" {
            fresh(&n, &[db]).await;
        }
        let mut a = Conn::open(&n, "", if db == "main" { "" } else { db }).await.unwrap();
        all(&mut a, match n.engine {
            Engine::Sqlite => &["create table m(id integer primary key autoincrement, j json, f datetime, t text default 'x', d real)", "insert into m(j, f, t, d) values ('{\"a\":1}', '2024-05-06 10:11:12', 'ñ', 0.1)"][..],
            Engine::Mysql => &["create table m(id int primary key auto_increment, j json, f datetime(6), t text default ('x'), d double, u varchar(40) default (uuid())) collate utf8mb4_0900_ai_ci", "insert into m(j, f, t, d) values ('{\"a\":1}', '2024-05-06 10:11:12', 'ñ😀', 0.1)"],
            Engine::Postgres => &["create table m(id bigint primary key generated by default as identity, j jsonb, f timestamptz, t text default 'x', d float8)", "insert into m(j, f, t, d) values ('{\"a\":1}', '2024-05-06 10:11:12+00', 'ñ', 0.1)"],
        }).await;
        fresh(&c, &["v_new"]).await;
        let mut b = Conn::open(&c, "", "v_new").await.unwrap();
        let o = serde_json::from_value(serde_json::json!({"only": [], "structure": true, "data": true, "exists": "skip", "create": false, "dry": false})).unwrap();
        let r = transfer::copy(&mut Side { db, c: &mut a }, &mut Side { db: "v_new", c: &mut b }, &o, &std::env::temp_dir(), &Default::default(), &|_| Ok(())).await.unwrap_or_else(|m| panic!("{:?}: {m:?}", n.engine));
        println!("   {:?}", serde_json::to_value(&r).unwrap()["notes"]);
        let got = b.run("select t, d, j from m", 9).await.unwrap().rows.remove(0);
        println!("   {got:?}");
        assert!(got[1] == Cell::Text("0.1".into()) || got[1] == Cell::Num { n: "0.1".into() }, "{got:?}");
        b.exec("insert into m(j) values ('2')").await.unwrap();
        assert_eq!(b.texts("select max(id) from m").await.unwrap()[0][0].as_deref(), Some("2"));
        drop(a);
        if db != "main" {
            Conn::open(&n, "", "").await.unwrap().exec(&format!("drop database {db}")).await.unwrap();
        }
    }
    let _ = std::fs::remove_file(&file);
});

// Cifrado y contraseña: con un servidor que solo habla TLS 1.0, «si se puede» entra sin cifrar y «obligatorio» falla.
each!(old_login, c, {
    let mut k = Conn::open(&Config { ssl: Ssl::Off, ..c.clone() }, "", "").await.unwrap();
    let my = c.engine == Engine::Mysql;
    let _ = k.exec(if my { "drop user 'v_u'@'localhost'" } else { "drop role v_u" }).await;
    k.exec(if my { "create user 'v_u'@'localhost' identified by 'cl@ve ñ'" } else { "create role v_u login password 'cl@ve ñ'" }).await.unwrap();
    for ssl in [Ssl::Off, Ssl::Prefer, Ssl::Require] {
        let how = format!("{ssl:?}");
        let r = Conn::open(&Config { ssl, user: "v_u".into(), ..c.clone() }, "cl@ve ñ", "").await;
        println!("   {how}: {:?}", r.as_ref().map(|_| ()).map_err(|m| m.as_str()));
        assert!(r.is_ok() || how == "Require", "{how}");
        drop(r);
        if my {
            assert!(Conn::open(&Config { user: "v_u".into(), ..c.clone() }, "otra", "").await.is_err());
        }
    }
    k.exec(if my { "drop user 'v_u'@'localhost'" } else { "drop role v_u" }).await.unwrap();
});

/// Archivos como los que dejaban SQLite 3.0 (formato 1, páginas de 1 KB, UTF-16) y SQLite 2.
#[tokio::test]
async fn old_sqlite_files() {
    let f = std::env::temp_dir().join(format!("beavon-viejo-{}.db", uuid::Uuid::new_v4()));
    create_sqlite(f.clone()).unwrap();
    let c = cfg(Engine::Sqlite, 0, "", f.to_str().unwrap());
    let mut k = Conn::open(&c, "", "").await.unwrap();
    all(&mut k, &["PRAGMA page_size = 1024", "PRAGMA encoding = 'UTF-16le'", "create table [cliente viejo](id integer primary key, nombre, saldo default 0)", "insert into [cliente viejo] values (1, 'Ñandú', 2.5)", "create index ix on [cliente viejo](nombre)", "create view v as select nombre from [cliente viejo]"]).await;
    drop(k);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let mut b = std::fs::read(&f).unwrap();
    assert_eq!((b[16], b[17], b[59]), (4, 0, 2), "página de 1 KB y UTF-16");
    b[44..48].copy_from_slice(&[0, 0, 0, 1]); // formato de esquema 1
    std::fs::write(&f, b).unwrap();
    let mut k = Conn::open(&c, "", "").await.unwrap();
    let t = TableRef { db: "main".into(), name: "cliente viejo".into(), ..Default::default() };
    assert_eq!(schema::table(&mut k, &t).await.unwrap().columns.len(), 3);
    let old = schema::columns(&mut k, &t).await.unwrap()[1].clone();
    alter(&mut k, Change::ChangeColumn { table: t.clone(), old, new: Column { name: "nombre".into(), ty: "text".into(), nullable: false, ..Default::default() } }).await;
    assert_eq!(k.texts("select nombre, saldo from [cliente viejo]").await.unwrap()[0], [Some("Ñandú".into()), Some("2.5".into())]);
    assert_eq!(k.texts("PRAGMA integrity_check").await.unwrap()[0][0].as_deref(), Some("ok"));
    drop(k);
    std::fs::write(&f, [&b"** This file contains an SQLite 2.1 database **\0"[..], &[0; 2000]].concat()).unwrap();
    let m = match Conn::open(&c, "", "").await {
        Ok(mut k) => schema::objects(&mut k, "main").await.unwrap_err(),
        Err(m) => m,
    };
    println!("SQLite 2: {m}");
    assert!(m.contains("SQLite 2"), "{m}");
    let _ = std::fs::remove_file(f);
}
