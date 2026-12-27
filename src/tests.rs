//! Pruebas contra motores reales. SQLite siempre; MySQL y PostgreSQL con CASTORSIN_TEST_MYSQL / CASTORSIN_TEST_PG (puerto local, usuario sin contraseña).
use crate::{db::*, ddl::{browse_sql, plan, Browse, Change, RowChange}, io, schema::{columns, databases, indexes, table, Column, TableRef}, *};

pub(crate) fn cfg(engine: Engine, port: u16, user: &str, database: &str) -> Config {
    Config { id: String::new(), name: "t".into(), engine, host: "127.0.0.1".into(), port, user: user.into(), database: database.into(), ssl: Ssl::Prefer, save_password: false, ..Default::default() }
}
fn tmp(n: &str) -> PathBuf {
    std::env::temp_dir().join(format!("castorsin-{}-{n}", uuid::Uuid::new_v4()))
}
fn t(s: &str) -> Cell {
    Cell::Text(s.into())
}
fn port(k: &str) -> Option<u16> {
    std::env::var(k).ok().map(|p| p.parse().unwrap())
}

/// Mismo recorrido en los tres motores: crear, editar, buscar, cambiar estructura, volcar y restaurar.
pub(crate) async fn tour(ses: Session, db: &str, other: &str, create: &[&str], schema: &str) {
    let e = ses.cfg.engine;
    let slot = ses.slot("a").await;
    let mut g = ses.ready(&slot, db).await.unwrap();
    let c = &mut g.as_mut().unwrap().0;
    for s in create {
        c.exec(s).await.unwrap_or_else(|m| panic!("{s}: {m}"));
    }
    let tr = |n: &str| TableRef { db: db.into(), schema: schema.into(), name: n.into() };
    let autor = tr("autor");
    let info = table(c, &autor).await.unwrap();
    assert!(!info.key.is_empty(), "{info:?}");
    assert_eq!(info.columns.iter().find(|c| c.name == "id").unwrap().pk, true);
    assert_eq!(table(c, &tr("libro")).await.unwrap().fks[0].ref_columns, ["id"]);
    assert!(table(c, &tr("v_autor")).await.unwrap().view);

    // Edición: comillas, barras, acentos, NULL, binarios y enteros grandes
    let big = "9007199254740993";
    let set = |v: &str| vec![("id".into(), t(big)), ("nombre".into(), t(v)), ("foto".into(), Cell::Blob { b: "00ff27".into(), len: 3 })];
    apply_rows(c, &autor, &[RowChange::Insert { set: set(r"O'Ñ\'; --") }]).await.unwrap();
    let cols = columns(c, &autor).await.unwrap();
    let view = Browse { search: r"ñ\'".to_uppercase(), limit: 100, ..Default::default() };
    let (q, n) = browse_sql(e, &autor, &cols, &info.key, &view);
    // LIKE de SQLite solo ignora mayúsculas en ASCII
    let r = c.run(&q, 9).await.unwrap();
    assert_eq!(r.rows.len(), 1, "{q}");
    assert_eq!(c.texts(&n).await.unwrap()[0][0].as_deref(), Some("1"));
    let at = |n: &str| r.columns.iter().position(|c| c.name == n).unwrap();
    assert_eq!(r.rows[0][at("nombre")], t(r"O'Ñ\'; --"));
    assert_eq!(r.rows[0][at("foto")], Cell::Blob { b: "00ff27".into(), len: 3 });
    let key: Vec<_> = info.key.iter().map(|k| (k.clone(), r.rows[0][at(k)].clone())).collect();
    apply_rows(c, &autor, &[RowChange::Update { key: key.clone(), set: vec![("nombre".into(), Cell::Null)] }]).await.unwrap();
    // Un fallo a mitad deshace todo
    let bad = [RowChange::Update { key: key.clone(), set: vec![("nombre".into(), t("no"))] }, RowChange::Insert { set: set("dup") }];
    assert!(apply_rows(c, &autor, &bad).await.is_err());
    assert_eq!(c.texts(&format!("SELECT count(*) FROM autor WHERE id = {big} AND nombre IS NULL")).await.unwrap()[0][0].as_deref(), Some("1"));
    apply_rows(c, &autor, &[RowChange::Delete { key: key.clone() }]).await.unwrap();
    assert!(apply_rows(c, &autor, &[RowChange::Delete { key }]).await.is_err());

    // Script: sentencia bajo el cursor, columnas sin filas y error con contexto
    let r = run_script(c, "select 1 as a; select 2 as b;", Some(20)).await.unwrap();
    assert_eq!((r.len(), r[0].columns[0].name.as_str()), (1, "b"));
    let r = run_script(c, "select nombre from autor where 1=0; select * from no_existe; select 1", None).await.unwrap();
    assert_eq!((r.len(), r[0].columns.len()), (2, 1));
    assert!(r[1].error.is_some());

    // Estructura
    let nueva = Column { name: "nota".into(), ty: "varchar(20)".into(), nullable: true, default: Some("'x'".into()), ..Default::default() };
    alter(c, Change::AddColumn { table: autor.clone(), column: nueva }).await;
    let old = columns(c, &autor).await.unwrap().into_iter().find(|c| c.name == "nota").unwrap();
    assert_eq!(old.default.as_deref().map(|d| d.starts_with("'x'")), Some(true), "{old:?}");
    let mut new = Column { name: "nota2".into(), ..old.clone() };
    new = Column { ty: "varchar(40)".into(), nullable: false, default: Some("'y'".into()), ..new };
    if e != Engine::Sqlite {
        new.comment = "it's".into();
    }
    alter(c, Change::ChangeColumn { table: autor.clone(), old, new: new.clone() }).await;
    let got = columns(c, &autor).await.unwrap().into_iter().find(|c| c.name == "nota2").unwrap();
    assert_eq!((got.nullable, &got.comment, &got.default.as_deref().map(|d| d.starts_with("'y'"))), (new.nullable, &new.comment, &Some(true)));
    relations(c, &tr).await;
    alter(c, Change::AddIndex { table: autor.clone(), name: "ix".into(), columns: vec!["nota2".into(), "id".into()], unique: true }).await;
    assert_eq!(indexes(c, &autor).await.unwrap().iter().find(|i| i.name == "ix").unwrap().columns, ["nota2", "id"]);

    // CSV de ida y vuelta
    let f = tmp("a.csv");
    std::fs::write(&f, "id;nombre;x\n70;\"a;b\";1\n71;;2\n").unwrap();
    assert_eq!(io::csv_preview(&f).unwrap().headers, ["id", "nombre", "x"]);
    assert_eq!(io::import_csv(c, &autor, &f, &["id".into(), "nombre".into(), "".into()], true).await.unwrap(), 2);
    assert!(io::import_csv(c, &autor, &f, &["id".into(), "nombre".into(), "".into()], true).await.is_err());
    for fmt in ["csv", "json", "sql"] {
        assert!(io::export_query(c, "select * from autor order by id", &f, fmt, "autor", &Default::default()).await.unwrap() >= 3);
        if fmt == "json" {
            let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            assert_eq!(v[0]["id"], 1);
        }
    }

    // Volcado, restauración en otra base y comparación con un segundo volcado
    let (a, b) = (tmp("1.sql"), tmp("2.sql"));
    let n = io::dump(c, db, &a, &[], true, true).await.unwrap();
    let code = std::fs::read_to_string(&a).unwrap();
    assert!(e == Engine::Sqlite || code.contains("contar") || code.contains("doble"));
    assert!(n > 4);
    drop(g);
    let ses2 = if e == Engine::Sqlite { Session::new(Config { database: other.into(), ..ses.cfg.clone() }, String::new()) } else { Session::new(ses.cfg.clone(), String::new()) };
    let slot = ses2.slot("b").await;
    let mut g = ses2.ready(&slot, other).await.unwrap();
    let c = &mut g.as_mut().unwrap().0;
    for _ in 0..2 {
        let r = io::run_file(c, &a).await.unwrap();
        assert!(r.error.is_none(), "{:?}\n{}", r.error, std::fs::read_to_string(&a).unwrap());
    }
    io::dump(c, other, &b, &[], true, true).await.unwrap();
    let norm = |p: &PathBuf| {
        let mut l: Vec<_> = std::fs::read_to_string(p).unwrap().lines().filter(|l| !l.starts_with("-- Beavon") && !l.starts_with("DROP ")).map(|l| l.trim_end_matches([',', ';']).to_string()).collect();
        l.sort();
        l
    };
    assert_eq!(norm(&a), norm(&b));
    for p in [f, a, b] {
        let _ = std::fs::remove_file(p);
    }
}

pub(crate) async fn alter(c: &mut Conn, ch: Change) {
    let p = make_plan(c, &ch).await.unwrap();
    apply_ddl(c, &p).await.unwrap_or_else(|m| panic!("{p:#?}\n{m}"));
}

/// Lo que hace el diagrama: tabla nueva, relación con campo nuevo, clave primaria y quitar relación.
async fn relations(c: &mut Conn, tr: &dyn Fn(&str) -> TableRef) {
    let e = c.engine();
    let col = |n: &str, pk: bool| Column { name: n.into(), ty: "bigint".into(), nullable: !pk, pk, ..Default::default() };
    alter(c, Change::CreateTable { table: tr("nota"), columns: vec![col("a", true), col("b", false)], fks: vec![] }).await;
    let link = |cols: &str, new| Change::AddFk { table: tr("nota"), name: format!("fk_{cols}"), columns: vec![cols.into()], ref_schema: "".into(), ref_table: "autor".into(), ref_columns: vec!["id".into()], on_delete: "CASCADE".into(), new_column: new };
    alter(c, link("autor_id", Some(col("autor_id", false)))).await;
    c.exec("insert into nota values (1, 5, 1)").await.unwrap();
    // Una fila huérfana impide crear la clave y no cambia nada
    let p = make_plan(c, &link("b", None)).await.unwrap();
    assert!(apply_ddl(c, &p).await.is_err());
    c.exec("update nota set b = 2").await.unwrap();
    alter(c, link("b", None)).await;
    let all = schema::tables(c, &tr("nota").db).await.unwrap();
    let n = all.iter().find(|t| t.name == "nota").unwrap();
    assert_eq!((n.columns.len(), n.fks.len()), (3, 2), "{n:?}");
    assert!(all.iter().find(|t| t.name == "libro").unwrap().fks[0].columns == ["autor_id"]);
    assert!(all.iter().all(|t| t.name != "v_autor"));
    for f in n.fks.clone() {
        alter(c, Change::DropFk { table: tr("nota"), name: f.name, columns: f.columns }).await;
    }
    // Tabla que nace con su clave foránea, y campo con comentario que también
    let fk = crate::schema::ForeignKey { name: "fk_voto".into(), columns: vec!["autor_id".into()], ref_table: "autor".into(), ref_columns: vec!["id".into()], on_delete: "NO ACTION".into(), ..Default::default() };
    alter(c, Change::CreateTable { table: tr("voto"), columns: vec![col("a", true), col("autor_id", false)], fks: vec![fk] }).await;
    let new = Column { comment: "it's".into(), ..col("otro_id", false) };
    alter(c, Change::AddFk { table: tr("voto"), name: "fk_otro".into(), columns: vec!["otro_id".into()], ref_schema: "".into(), ref_table: "autor".into(), ref_columns: vec!["id".into()], on_delete: "NO ACTION".into(), new_column: Some(new) }).await;
    let v = table(c, &tr("voto")).await.unwrap();
    assert_eq!((v.columns.len(), v.fks.len()), (3, 2), "{v:?}");
    assert!(e == Engine::Sqlite || v.columns[2].comment == "it's");
    assert!(c.exec("insert into voto values (1, 987654, null)").await.is_err());
    c.exec("drop table voto").await.unwrap();
    let old = indexes(c, &tr("nota")).await.unwrap().into_iter().find(|i| i.primary).map(|i| i.name).or((e == Engine::Sqlite).then(String::new));
    alter(c, Change::SetPk { table: tr("nota"), columns: vec!["a".into(), "b".into()], old }).await;
    let i = table(c, &tr("nota")).await.unwrap();
    assert!(i.fks.is_empty());
    assert_eq!(i.columns.iter().filter(|c| c.pk).count(), 2);
    assert_eq!(c.texts("select b from nota").await.unwrap()[0][0].as_deref(), Some("2"));
    alter(c, Change::DropTable { table: tr("nota"), view: false, materialized: false }).await;
    if e == Engine::Sqlite {
        assert_eq!(c.texts("PRAGMA foreign_keys").await.unwrap()[0][0].as_deref(), Some("1"));
        assert_eq!(schema::triggers(c).await.unwrap().len(), 1, "la reconstrucción perdió el trigger");
    }
}

/// Todas las filas de esas tablas.
pub(crate) fn whole(l: &[(String, String)]) -> Vec<compare::RowsOf> {
    l.iter().map(|t| compare::RowsOf { schema: t.0.clone(), name: t.1.clone(), pick: None }).collect()
}

/// Igualar dos bases distintas en todo y comprobar que después no queda ninguna diferencia.
pub(crate) async fn compares(a: &mut Conn, da: &str, b: &mut Conn, db: &str, dir: &Path) {
    use compare::*;
    macro_rules! side { ($c:expr, $d:expr) => { Side { db: $d, c: &mut *$c } }; }
    let sh = shape(side!(a, da), side!(b, db), None).await.unwrap();
    assert!(sh.items.len() >= 5, "{:#?}", sh.items);
    for k in ["add", "drop", "change"] {
        assert!(sh.items.iter().any(|i| i.kind == "table" && i.status == k), "{k}");
    }
    let sch = &sh.tables[0].0;
    let d = rows(side!(a, da), side!(b, db), sch, "cliente", None, None).await.unwrap();
    assert_eq!((d.add, d.change, d.drop, d.same), (2, 2, 1, 1), "{d:#?}");
    let c = d.samples.iter().find(|s| s.status == "change").unwrap();
    assert_ne!(c.a, c.b);
    assert!(c.b.is_some());
    let d = rows(side!(a, da), side!(b, db), sch, "sinclave", None, None).await.unwrap();
    assert!(d.whole && d.add == 2 && d.drop == 1, "{d:#?}");

    let stmts: Vec<Stmt> = sh.items.iter().flat_map(|i| i.stmts.clone()).collect();
    let say = |_: String| Ok(());
    let r = sync(side!(a, da), side!(b, db), stmts, &whole(&sh.tables), Some((dir, "copia")), &say).await.unwrap_or_else(|m| panic!("{m}\n{:#?}", sh.items));
    assert!(std::fs::metadata(r.backup.unwrap()).unwrap().len() > 100);
    let again = shape(side!(a, da), side!(b, db), None).await.unwrap();
    assert!(again.items.is_empty(), "{:#?}", again.items);
    for (s, n) in &sh.tables {
        let d = rows(side!(a, da), side!(b, db), s, n, None, None).await.unwrap();
        assert_eq!((d.add, d.change, d.drop), (0, 0, 0), "{n}: {d:#?}");
    }
    // Copiar solo la hija dejaría filas huérfanas: se rechaza y no toca nada
    let pg = a.engine() == Engine::Postgres;
    a.exec(if pg { "insert into cliente(id, correo, zona) values (900, 'n@x', 'n')" } else { "insert into cliente(id, correo) values (900, 'n@x')" }).await.unwrap();
    a.exec("insert into pedido(id, cliente_id) values (900, 900)").await.unwrap();
    let only = [(sch.clone(), "pedido".to_string())];
    let r = sync(side!(a, da), side!(b, db), vec![], &whole(&only), None, &say).await;
    assert!(r.unwrap_err().contains("marca también las filas"));
    assert_eq!(rows(side!(a, da), side!(b, db), sch, "pedido", None, None).await.unwrap().add, 1);
    let r = sync(side!(a, da), side!(b, db), vec![], &whole(&[only[0].clone(), (sch.clone(), "cliente".into())]), None, &say).await.unwrap();
    assert_eq!(r.rows, 2);
}

pub(crate) const ROWS_A: &str = "insert into cliente(id, nombre, correo, saldo) values (1,'Ana','a@x',1.5),(2,'Luis','b@x',2),(3,'O''Ñ\"','c@x',null),(4,'Cuatro','d@x',4),(5,'Cinco','e@x',5)";
// 1 y 2 tienen los correos cruzados: el índice único obliga a no actualizar fila a fila
pub(crate) const ROWS_B: &str = "insert into cliente(id, nombre, correo) values (1,'Ana','b@x'),(2,'Luis','a@x'),(3,'O''Ñ\"','c@x'),(9,'Sobra','z@x')";

pub(crate) async fn cancels(ses: Session, db: &str, slow: &str) {
    let ses = Arc::new(ses);
    let s2 = ses.clone();
    let slot = ses.slot("q").await;
    let mut g = ses.ready(&slot, db).await.unwrap();
    let t0 = std::time::Instant::now();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        s2.cancel("q").await.unwrap();
    });
    let _ = g.as_mut().unwrap().0.run(slow, 10).await;
    assert!(t0.elapsed().as_secs() < 8, "no se canceló");
    drop(g);
    let mut g = ses.ready(&slot, db).await.unwrap();
    assert_eq!(g.as_mut().unwrap().0.texts("select 1").await.unwrap()[0][0].as_deref(), Some("1"));
}

#[tokio::test]
async fn sqlite() {
    let (a, b) = (tmp("a.db"), tmp("b.db"));
    create_sqlite(a.clone()).unwrap();
    create_sqlite(b.clone()).unwrap();
    assert!(create_sqlite(a.clone()).is_err());
    let c = cfg(Engine::Sqlite, 0, "", a.to_str().unwrap());
    let ddl = [
        "create table autor(id integer primary key, nombre text, foto blob, peso real default 1.5)",
        "create table libro(id integer primary key, autor_id int references autor(id) on delete cascade, titulo)",
        "insert into autor(id,nombre) values (1,'Ana'),(2,'Luis')",
        "insert into libro values (1,1,'A'),(2,1,3),(3,2,2.5)",
        "create view v_autor as select id, nombre from autor",
        "create trigger tr after insert on libro begin update autor set peso = 2 where id = new.autor_id; select 1; end",
    ];
    // En SQLite mayúscula/minúscula de Ñ no se ignora: la búsqueda del recorrido ya va en mayúsculas
    tour(Session::new(c.clone(), String::new()), "main", b.to_str().unwrap(), &ddl, "").await;
    cancels(Session::new(c, String::new()), "main", "with recursive r(n) as (select 1 union all select n+1 from r) select count(*) from r").await;
    for p in [a, b] {
        let _ = std::fs::remove_file(p);
    }
}

pub(crate) async fn all(c: &mut Conn, list: &[&str]) {
    for s in list {
        c.exec(s).await.unwrap_or_else(|m| panic!("{s}: {m}"));
    }
}

#[tokio::test]
async fn compare_sqlite() {
    let dir = tmp("cmp");
    std::fs::create_dir(&dir).unwrap();
    let mut k = vec![];
    for n in ["a.db", "b.db"] {
        create_sqlite(dir.join(n)).unwrap();
        k.push(Conn::open(&cfg(Engine::Sqlite, 0, "", dir.join(n).to_str().unwrap()), "", "").await.unwrap());
    }
    let mut b = k.pop().unwrap();
    let mut a = k.pop().unwrap();
    all(&mut a, &[
        "create table cliente(id integer primary key, nombre text, correo text unique, saldo real, alta text not null default 'hoy', zona text not null check(zona <> 'z') default 'n')",
        "create table pedido(id integer primary key, cliente_id int references cliente(id) on delete cascade, total)",
        "create table sinclave(x int, y text)",
        "create table nueva(a int, b int, primary key(a, b)) without rowid",
        "create index ix on pedido(cliente_id)",
        "create view v as select id, saldo from cliente",
        "create trigger tr after insert on pedido begin update cliente set nombre = 'T' where id = new.cliente_id; end",
        ROWS_A, "insert into pedido values (1,1,'x'),(2,5,2.5)", "update cliente set nombre='Ana' where id=1", "update cliente set nombre='Cinco' where id=5",
        "insert into sinclave values (1,'a'),(1,'a'),(null,null)", "insert into nueva values (1,1),(1,2)",
    ]).await;
    all(&mut b, &[
        "CREATE TABLE \"cliente\"(id INTEGER PRIMARY KEY, nombre varchar(5), correo text UNIQUE, vieja int)",
        "create table pedido(id integer primary key, cliente_id int, total)",
        "create table sinclave(x int, y text)", "create table vieja(q int)",
        "create view v as select id from cliente", "create view sobra as select id from cliente",
        "create trigger otro after delete on pedido begin select 1; end",
        ROWS_B, "insert into pedido values (1,9,'x'),(7,1,1)", "insert into sinclave values (1,'a'),(8,'b')",
    ]).await;
    // La fila 3 difiere en columnas que B aún no tiene, así que cuenta como igual
    compares(&mut a, "main", &mut b, "main", &dir).await;
    drop((a, b));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn compare_mysql() {
    let Some(p) = port("CASTORSIN_TEST_MYSQL") else { return };
    let c = cfg(Engine::Mysql, p, "root", "");
    let mut k = Conn::open(&c, "", "").await.unwrap();
    all(&mut k, &["drop database if exists c_a", "drop database if exists c_b", "create database c_a", "create database c_b character set latin1"]).await;
    let (mut a, mut b) = (Conn::open(&c, "", "c_a").await.unwrap(), Conn::open(&c, "", "c_b").await.unwrap());
    all(&mut a, &[
        "create table cliente(id int primary key auto_increment, nombre varchar(60) comment 'a, \\'b\\'', correo varchar(80) not null unique, saldo decimal(10,2), alta datetime not null default current_timestamp, largo int generated always as (length(nombre)) virtual, zona varchar(9) not null default 'n', ts timestamp null, constraint ck check (zona <> 'z')) comment='c'",
        "create table pedido(id int primary key, cliente_id int, total double, constraint fk_p foreign key (cliente_id) references cliente(id) on delete cascade)",
        "create table sinclave(x int, y text)",
        "create table nueva(a int, b varbinary(9), primary key(a, b), key ix (b))",
        "create view a1 as select id, saldo from cliente", "create view v as select id from a1",
        "create trigger tr after insert on pedido for each row begin update cliente set zona = 'T' where id = new.cliente_id; end",
        ROWS_A, "insert into pedido values (1,1,0.1),(2,5,2.5)", "update cliente set zona='n', alta='2020-01-01', ts='2020-01-01 10:00'",
        "insert into sinclave values (1,'a'),(1,'a'),(null,null)", "insert into nueva values (1,0x00ff27),(1,0x5c)",
    ]).await;
    all(&mut b, &[
        "create table cliente(id int primary key auto_increment, nombre varchar(40), correo varchar(80) unique, vieja int, key kv (vieja))",
        "create table pedido(id int primary key, cliente_id int, total double, constraint fk_x foreign key (cliente_id) references cliente(id))",
        "create table sinclave(x int, y text)", "create table vieja(q int, c int, constraint fk_v foreign key (c) references cliente(id))",
        "create view v as select id, vieja from cliente", "create view sobra as select id from cliente",
        ROWS_B, "insert into pedido values (1,9,1),(7,1,1)", "insert into sinclave values (1,'a'),(8,'b')",
    ]).await;
    compares(&mut a, "c_a", &mut b, "c_b", &std::env::temp_dir()).await;
}

#[tokio::test]
async fn compare_postgres() {
    let Some(p) = port("CASTORSIN_TEST_PG") else { return };
    let c = cfg(Engine::Postgres, p, "postgres", "");
    let mut k = Conn::open(&c, "", "").await.unwrap();
    all(&mut k, &["drop database if exists c_a", "drop database if exists c_b", "create database c_a", "create database c_b", "drop role if exists c_r", "create role c_r login"]).await;
    // La segunda vuelta usa un usuario normal, que no puede pausar las claves foráneas
    for user in ["postgres", "c_r"] {
        all(&mut k, &["drop database c_b", &format!("create database c_b owner {user}")]).await;
        if user == "postgres" {
            let mut a = Conn::open(&c, "", "c_a").await.unwrap();
            all(&mut a, &[
                "create type animo as enum ('feliz','gris','triste')",
                "create table cliente(id serial primary key, nombre text, correo varchar(80) not null constraint uq unique deferrable, saldo numeric(10,2), alta timestamptz not null default now(), n int generated always as identity, doble int generated always as (id * 2) stored, e animo default 'gris', tags text[] not null default '{}', zona varchar(9) not null)",
                "comment on column cliente.nombre is 'el nombre'",
                "create table pedido(id int primary key, cliente_id int constraint fk_p references cliente(id) on delete cascade, total float8)",
                "create table sinclave(x int, y jsonb)",
                "create table nueva(a int, b bytea, primary key(a, b))", "create index ix on nueva (lower(a::text)) where a > 0",
                "create view v0 as select id, saldo from cliente", "create view v as select id from v0",
                "create function f() returns trigger language plpgsql as $$ begin update cliente set zona = 'T' where id = new.cliente_id; return new; end $$",
                "create trigger tr after insert on pedido for each row execute function f()",
                &ROWS_A.replace("saldo)", "saldo, zona)").replace("),(", ",'n'),(").replace("',5)", "',5,'n')"),
                "insert into pedido values (1,1,0.1),(2,5,2.5)", "update cliente set zona='n', alta='2020-01-01'",
                "insert into sinclave values (1,'\"a\"'),(1,'\"a\"'),(null,null)", "insert into nueva values (1,'\\x00ff27'),(1,'\\x5c')",
            ]).await;
        }
        let mut b = Conn::open(&Config { user: user.into(), ..c.clone() }, "", "c_b").await.unwrap();
        all(&mut b, &[
            "create type animo as enum ('feliz','triste')",
            "create table cliente(id serial primary key, nombre varchar(40), correo varchar(80) constraint uq unique deferrable, vieja int, n int generated always as identity)",
            "create table pedido(id int primary key, cliente_id int constraint fk_x references cliente(id) on delete cascade, total float8)",
            "create table sinclave(x int, y jsonb)", "create table vieja(q int, c int references cliente(id))",
            "create view v as select id, nombre from cliente", "create view sobra as select nombre from cliente", "create view v0 as select id, nombre from cliente",
            ROWS_B, "insert into pedido values (1,9,1),(7,1,1)", "insert into sinclave values (1,'\"a\"'),(8,'2')",
        ]).await;
        let mut a = Conn::open(&c, "", "c_a").await.unwrap();
        all(&mut a, &["delete from cliente where id = 900"]).await;
        compares(&mut a, "c_a", &mut b, "c_b", &std::env::temp_dir()).await;
        // La secuencia sigue tras el último id copiado
        b.exec("insert into cliente(correo, zona) values ('seq', 'q')").await.unwrap();
    }
}

/// Lo que MariaDB hace distinto: JSON como longtext con CHECK, valores por defecto ya entre comillas, secuencias y tipos propios.
#[tokio::test]
async fn maria_tour() {
    let Some(p) = port("CASTORSIN_TEST_MARIA") else { return };
    let c = cfg(Engine::Mysql, p, "root", "");
    let mut k = Conn::open(&c, "", "").await.unwrap();
    assert!(k.maria().await.unwrap());
    for s in ["drop database if exists tienda_carga_ma", "drop database if exists tienda_carga_mb", "create database tienda_carga_ma collate utf8mb4_uca1400_ai_ci", "create database tienda_carga_mb"] {
        k.exec(s).await.unwrap();
    }
    let ddl = [
        "create sequence numeros start with 100 increment by 5",
        r"create table autor(id bigint primary key auto_increment, nombre varchar(60) default 'el \'x\' \\ y' comment 'el \'nombre\'', foto varbinary(20), bits bit(4) default b'101', d date default '2020-01-02', ts timestamp default current_timestamp on update current_timestamp, j json, e enum('a','b') default 'a', g int generated always as (length(nombre)) persistent, v int as (g + 1) virtual, u varchar(40) default (uuid()), nn int default null, n int default nextval(numeros), id2 uuid, ip inet6, nulo varchar(9) default 'NULL', check (nn > 0))",
        "create table libro(id int primary key, autor_id bigint, precio decimal(10,2), titulo text default 'sin título', constraint fk_l foreign key (autor_id) references autor(id) on delete cascade)",
        r#"insert into autor(id,nombre,j,id2,ip) values (1,'Ana','{"a": "x"}','123e4567-e89b-12d3-a456-426655440000','::1'),(2,'Lu\\is\n',null,null,null)"#,
        "insert into libro values (1,1,10.50,'A'),(2,1,0.1,'B'),(3,2,null,null)",
        "create view a_primera as select id from libro",
        "create view v_autor as select a.id, a.nombre from autor a join a_primera p on p.id = a.id",
        "create procedure contar(in x int) begin select count(*) from autor where id > x; end",
    ];
    tour(Session::new(c.clone(), String::new()), "tienda_carga_ma", "tienda_carga_mb", &ddl, "").await;
    let tr = TableRef { db: "tienda_carga_ma".into(), name: "autor".into(), ..Default::default() };
    let cs = columns(&mut k, &tr).await.unwrap();
    let def = |n: &str| cs.iter().find(|c| c.name == n).unwrap().default.clone();
    assert_eq!(def("nn"), None);
    assert_eq!(def("nulo").as_deref(), Some("'NULL'"));
    // Cambiar cada columna sin tocar nada más no debe perder ni duplicar su definición
    let show = "show create table tienda_carga_ma.autor";
    let before = k.texts(show).await.unwrap()[0][1].clone();
    for old in cs.iter().filter(|c| c.name != "id" && !c.generated) {
        let new = Column { comment: format!("{} .", old.comment), ..old.clone() };
        for (a, b) in [(old, &new), (&new, old)] {
            let p = make_plan(&mut k, &Change::ChangeColumn { table: tr.clone(), old: a.clone(), new: b.clone() }).await.unwrap();
            apply_ddl(&mut k, &p).await.unwrap_or_else(|m| panic!("{p:#?}\n{m}"));
        }
    }
    assert_eq!(k.texts(show).await.unwrap()[0][1], before);
    for d in ["tienda_carga_ma", "tienda_carga_mb"] {
        k.exec(&format!("drop database {d}")).await.unwrap();
    }
}

#[tokio::test]
async fn mysql() {
    let Some(p) = port("CASTORSIN_TEST_MYSQL") else { return };
    let c = cfg(Engine::Mysql, p, "root", "");
    let mut k = Conn::open(&c, "", "").await.unwrap();
    for s in ["drop database if exists t_a", "drop database if exists t_b", "create database t_a", "create database t_b"] {
        k.exec(s).await.unwrap();
    }
    assert!(databases(&mut k).await.unwrap().contains(&"t_a".to_string()));
    let ddl = [
        "create table autor(id bigint primary key auto_increment, nombre varchar(60) comment 'el \\'nombre\\'', foto varbinary(20), bits bit(4) default b'101', d date default '2020-01-02', ts timestamp default current_timestamp on update current_timestamp, j json, e enum('a','b') default 'a', g int generated always as (length(nombre)), u varchar(40) default (uuid()))",
        "create table libro(id int primary key, autor_id bigint, precio decimal(10,2), titulo text, constraint fk_l foreign key (autor_id) references autor(id) on delete cascade)",
        "insert into autor(id,nombre,j) values (1,'Ana','{\"a\": \"x\\\\\"y\"}'),(2,'Lu\\\\is\n',null)",
        "insert into libro values (1,1,10.50,'A'),(2,1,0.1,'B'),(3,2,null,null)",
        "create view a_primera as select id from libro",
        "create view v_autor as select a.id, a.nombre from autor a join a_primera p on p.id = a.id",
        "create procedure contar(in x int) begin select count(*) from autor where id > x; end",
    ];
    tour(Session::new(c.clone(), String::new()), "t_a", "t_b", &ddl, "").await;
    let r = k.run("select b.bits, b.d, b.ts, b.j, b.e from t_a.autor b", 5).await.unwrap();
    assert_eq!(r.rows[0][0], t("5"));
    assert_eq!(r.rows[0][1], t("2020-01-02"));
    // Cambiar solo el tipo conserva ON UPDATE y el valor por defecto
    let tr = TableRef { db: "t_a".into(), name: "autor".into(), ..Default::default() };
    for (n, ty) in [("ts", "timestamp(3)"), ("u", "varchar(50)"), ("bits", "bit(5)")] {
        let old = columns(&mut k, &tr).await.unwrap().into_iter().find(|c| c.name == n).unwrap();
        let mut new = Column { ty: ty.into(), ..old.clone() };
        if n == "ts" {
            new.default = Some("CURRENT_TIMESTAMP(3)".into());
            new.on_update = "CURRENT_TIMESTAMP(3)".into();
        }
        apply_ddl(&mut k, &plan(Engine::Mysql, &Change::ChangeColumn { table: tr.clone(), old: old.clone(), new }).unwrap()).await.unwrap();
        let now = columns(&mut k, &tr).await.unwrap().into_iter().find(|c| c.name == n).unwrap();
        assert_eq!(now.ty, ty);
        assert_eq!(now.on_update.is_empty(), old.on_update.is_empty());
        assert!(now.default.is_some());
    }
    apply_rows(&mut k, &tr, &[RowChange::Update { key: vec![("id".into(), t("1"))], set: vec![("bits".into(), t("7")), ("j".into(), t("[1]")), ("e".into(), t("b"))] }]).await.unwrap();
    cancels(Session::new(c, String::new()), "", "select benchmark(900000000, sha2('a',512))").await;
}

#[tokio::test]
async fn postgres() {
    let Some(p) = port("CASTORSIN_TEST_PG") else { return };
    let c = cfg(Engine::Postgres, p, "postgres", "");
    let mut k = Conn::open(&c, "", "").await.unwrap();
    for s in ["drop database if exists t_a", "drop database if exists t_b", "create database t_a", "create database t_b"] {
        k.exec(s).await.unwrap();
    }
    let ddl = [
        "create type animo as enum ('feliz','triste')",
        "create table autor(id bigint primary key, nombre varchar(60), foto bytea, e animo default 'feliz', tags int[] default '{1,2}', j jsonb, ok bool default true, ts timestamptz default now(), u uuid default gen_random_uuid(), n numeric(12,3), g bigint generated always as (id*2) stored)",
        "create table libro(id serial primary key, autor_id bigint constraint fk_l references autor(id) on delete cascade, n int generated always as identity, titulo text check (titulo <> 'z'))",
        "insert into autor(id,nombre,j,n) values (1,'Ana','{\"a\":\"x\\\"y\"}',1.5),(2,E'Lu\\\\is\\n',null,null)",
        "insert into libro(autor_id,titulo) values (1,'A'),(1,'B'),(2,null)",
        "create index ix_l on libro (lower(titulo))",
        "create view v_autor as select id, nombre from autor",
        "create function doble(x int) returns int language sql immutable as 'select x * 2'",
        "create view a_segunda as select * from v_autor",
    ];
    tour(Session::new(c.clone(), String::new()), "t_a", "t_b", &ddl, "public").await;
    let mut a = Conn::open(&c, "", "t_a").await.unwrap();
    let r = a.run("select e, tags, j, ok, u, n from autor order by id", 5).await.unwrap();
    assert_eq!(r.rows[0][..2], [t("feliz"), t("{1,2}")]);
    assert_eq!(r.rows[0][3], t("true"));
    let tr = TableRef { db: "t_a".into(), schema: "public".into(), name: "autor".into() };
    let up = |n: &str, v: &str| [RowChange::Update { key: vec![("id".into(), t("1"))], set: vec![(n.into(), t(v))] }];
    for (n, v) in [("e", "triste"), ("tags", "{5}"), ("j", "[1]"), ("ok", "false"), ("ts", "2020-01-01 10:00"), ("u", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"), ("n", "3.25")] {
        apply_rows(&mut a, &tr, &up(n, v)).await.unwrap_or_else(|m| panic!("{n}: {m}"));
    }
    // Un texto demasiado largo debe fallar, no truncarse
    assert!(apply_rows(&mut a, &tr, &up("nombre", &"x".repeat(61))).await.is_err());
    // BEGIN sigue abierto entre ejecuciones de la misma pestaña
    let r = run_script(&mut a, "begin; delete from libro;", None).await.unwrap();
    assert_eq!(r[1].affected, 3);
    run_script(&mut a, "rollback", None).await.unwrap();
    assert_eq!(a.texts("select count(*) from libro").await.unwrap()[0][0].as_deref(), Some("3"));
    cancels(Session::new(c, String::new()), "", "select pg_sleep(30)").await;
}

type Parts = Vec<(String, String)>;

/// Diferencias de una tabla, ordenadas.
pub(crate) async fn pending(a: &mut compare::Side<'_>, b: &mut compare::Side<'_>, t: &(String, String)) -> Parts {
    let s = compare::shape(compare::Side { db: a.db, c: a.c }, compare::Side { db: b.db, c: b.c }, None).await.unwrap();
    let mut l: Parts = s.items.into_iter().filter(|i| i.kind == "table" && i.schema == t.0 && i.name == t.1).flat_map(|i| i.diffs).map(|d| (d.kind, d.name)).collect();
    l.sort();
    l
}

async fn try_parts(a: &mut compare::Side<'_>, b: &mut compare::Side<'_>, t: &(String, String), parts: &[(String, String)]) -> Res<()> {
    let only = [compare::Only { schema: t.0.clone(), name: t.1.clone(), parts: parts.to_vec() }];
    let s = compare::shape(compare::Side { db: a.db, c: a.c }, compare::Side { db: b.db, c: b.c }, Some(&only)).await?;
    assert_eq!(s.items.len(), 1);
    let i = s.items.into_iter().next().unwrap();
    assert!(i.diffs.len() == parts.len() && i.diffs.iter().all(|d| parts.contains(&(d.kind.clone(), d.name.clone()))), "{parts:?}: {:?}", i.diffs);
    assert!(!i.stmts.is_empty(), "{parts:?}: {}", i.note);
    let sql: Vec<String> = i.stmts.iter().map(|s| s.sql.clone()).collect();
    compare::sync(compare::Side { db: a.db, c: a.c }, compare::Side { db: b.db, c: b.c }, i.stmts, &[], None, &|_| Ok(())).await.map_err(|m| format!("{m}\n{sql:#?}"))?;
    Ok(())
}

/// Iguala solo esas diferencias y comprueba que quedan exactamente las demás.
pub(crate) async fn choose(a: &mut compare::Side<'_>, b: &mut compare::Side<'_>, t: &(String, String), parts: &[(&str, &str)]) {
    let parts: Parts = parts.iter().map(|p| (p.0.into(), p.1.into())).collect();
    let mut want = pending(a, b, t).await;
    try_parts(a, b, t, &parts).await.unwrap_or_else(|m| panic!("{parts:?}: {m}"));
    want.retain(|d| !parts.contains(d));
    assert_eq!(pending(a, b, t).await, want, "tras elegir {parts:?}");
}

/// Iguala las diferencias que quedan de una en una: los campos primero y las relaciones al final.
pub(crate) async fn one_by_one(a: &mut compare::Side<'_>, b: &mut compare::Side<'_>, t: &(String, String)) {
    loop {
        let mut l = pending(a, b, t).await;
        l.sort_by_key(|d| ["values", "column", "primary", "check", "index", "fk", "options"].iter().position(|k| *k == d.0));
        let Some(d) = l.first() else { break };
        choose(a, b, t, &[(&d.0, &d.1)]).await;
    }
}

/// `t` y `falta` a trozos: `first` se elige junto y el resto, de uno en uno.
async fn partial(a: &mut Conn, da: &str, b: &mut Conn, db: &str, schema: &str, first: &[(&str, &str)], some: &[(&str, &str)]) {
    let (mut a, mut b) = (compare::Side { db: da, c: a }, compare::Side { db, c: b });
    let (t, f) = ((schema.to_string(), "t".to_string()), (schema.to_string(), "falta".to_string()));
    choose(&mut a, &mut b, &t, first).await;
    let r = b.c.texts("select id, vieja, nombre from t order by id").await.unwrap();
    assert_eq!(r, [[Some("1".to_string()), Some("11".into()), Some("uno".into())], [Some("2".into()), Some("22".into()), None]]);
    // Lo ya igualado y lo que nunca existió no se pueden elegir
    for p in [first[0], ("column", "no existe")] {
        assert!(try_parts(&mut a, &mut b, &t, &[(p.0.into(), p.1.into())]).await.unwrap_err().contains("cambió desde que se comparó"));
    }
    one_by_one(&mut a, &mut b, &t).await;
    assert_eq!(b.c.texts("select id, nombre from t where nombre = 'uno' or nombre = '' order by id").await.unwrap().len(), 2);

    assert!(try_parts(&mut a, &mut b, &f, &[("index".into(), "ix_f".into())]).await.unwrap_err().contains("Marca al menos un campo"));
    choose(&mut a, &mut b, &f, some).await;
    one_by_one(&mut a, &mut b, &f).await;
}

#[tokio::test]
async fn partial_sqlite() {
    let dir = tmp("parcial");
    std::fs::create_dir(&dir).unwrap();
    let mut k = vec![];
    for n in ["a.db", "b.db"] {
        create_sqlite(dir.join(n)).unwrap();
        k.push(Conn::open(&cfg(Engine::Sqlite, 0, "", dir.join(n).to_str().unwrap()), "", "").await.unwrap());
    }
    let (mut b, mut a) = (k.pop().unwrap(), k.pop().unwrap());
    all(&mut a, &[
        "create table padre(id integer primary key)",
        "create table t(id int not null, \"nueva, sí\" text not null default 'n', nombre varchar(60) not null, monto decimal(10,2), calc int generated always as (id * 2) stored, padre_id int, otra int, primary key (id), unique (monto), constraint ck check (otra <> 5), foreign key (padre_id) references padre(id) on delete cascade) without rowid",
        "create index ix on t (nombre)", "create index ix_n on t (\"nueva, sí\")",
        "create table falta(id int, a varchar(9) not null default 'q', b int check (b > 0), padre_id int, primary key (id), foreign key (padre_id) references padre(id))", "create index ix_f on falta (a)", "create index ix_b on falta (b)",
    ]).await;
    all(&mut b, &[
        "create table padre(id integer primary key)", "create table bitacora(x)",
        "create table t(id int, vieja int, nombre varchar(40), monto decimal(10,2), padre_id int, otra varchar(5), check (vieja > 0))",
        "create index kb on t (monto)", "create index kv on t (vieja)", "create trigger tr after insert on t begin insert into bitacora values (new.id); end",
        "insert into t values (1, 11, 'uno', 1.5, null, null), (2, 22, null, null, null, null)", "delete from bitacora",
    ]).await;
    {
        let (mut a, mut b) = (compare::Side { db: "main", c: &mut a }, compare::Side { db: "main", c: &mut b });
        let t = (String::new(), "t".to_string());
        let p = |k: &str, n: &str| (k.to_string(), n.to_string());
        let t = if pending(&mut a, &mut b, &t).await.is_empty() { ("main".to_string(), "t".to_string()) } else { t };
        // Un índice sin su campo, o un campo que se va y deja su índice
        assert!(try_parts(&mut a, &mut b, &t, &[p("index", "ix_n")]).await.unwrap_err().contains("«nueva, sí»"));
        assert!(try_parts(&mut a, &mut b, &t, &[p("column", "vieja"), p("check", "CHECK ( VIEJA > 0 )")]).await.unwrap_err().contains("«vieja»"));
        // Solo índices: la tabla no se reconstruye
        choose(&mut a, &mut b, &t, &[("index", "ix")]).await;
        choose(&mut a, &mut b, &t, &[("column", "vieja"), ("check", "CHECK ( VIEJA > 0 )"), ("index", "kv")]).await;
        all(b.c, &["alter table t add column vieja int", "update t set vieja = id * 11"]).await;
        partial(a.c, "main", b.c, "main", &t.0, &[("column", "nueva, sí"), ("index", "ix_n"), ("column", "otra"), ("index", "kb")], &[("column", "id"), ("column", "a"), ("primary", "PRIMARY KEY ( ID )"), ("index", "ix_f"), ("options", "")]).await;
        assert_eq!(schema::triggers(b.c).await.unwrap().len(), 1);
    }
    drop((a, b));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn partial_mysql() {
    let Some(p) = port("CASTORSIN_TEST_MYSQL") else { return };
    let c = cfg(Engine::Mysql, p, "root", "");
    let mut k = Conn::open(&c, "", "").await.unwrap();
    all(&mut k, &["drop database if exists c_pa", "drop database if exists c_pb", "create database c_pa", "create database c_pb character set latin1"]).await;
    let (mut a, mut b) = (Conn::open(&c, "", "c_pa").await.unwrap(), Conn::open(&c, "", "c_pb").await.unwrap());
    all(&mut a, &[
        "create table padre(id int primary key)",
        "create table t(id int not null, nueva varchar(10) not null default 'n' comment 'a, b', nombre varchar(60) not null, igual varchar(9), monto decimal(10,2), calc int generated always as (id * 2) stored, padre_id int, otra int, primary key (id), key ix (nombre), key ix_n (nueva), unique key uq (monto), constraint fk_t foreign key (padre_id) references padre(id) on delete cascade, constraint ck check (otra <> 5)) comment='c'",
        "create table falta(id int auto_increment, a varchar(9) not null default 'q', b int, padre_id int, primary key (id), key ix_f (a), key ix_b (b), constraint fk_f foreign key (padre_id) references padre(id), constraint ck_f check (b > 0)) comment='f'",
    ]).await;
    all(&mut b, &[
        "create table padre(id int primary key)",
        "create table t(id int, vieja int, nombre varchar(40), igual varchar(9), monto decimal(10,2), padre_id int, otra varchar(5), nota varchar(5), key kb (monto))",
        "insert into t values (1, 11, 'uno', 'ñ', 1.5, null, null, 'ñ'), (2, 22, null, null, null, null, null, null)",
    ]).await;
    // Las opciones cambian el juego de caracteres: las columnas distintas que no se eligen siguen en latin1
    partial(&mut a, "c_pa", &mut b, "c_pb", "", &[("options", ""), ("column", "nueva"), ("index", "ix_n"), ("index", "kb")], &[("column", "id"), ("column", "a"), ("primary", ""), ("index", "ix_f")]).await;
    assert_eq!(b.texts("select igual from t where id = 1").await.unwrap()[0][0].as_deref(), Some("ñ"));
    all(&mut b, &["drop table t", "create table t(id int, nombre varchar(40), nota varchar(5) default 'ñ')"]).await;
    let (mut a, mut b) = (compare::Side { db: "c_pa", c: &mut a }, compare::Side { db: "c_pb", c: &mut b });
    choose(&mut a, &mut b, &(String::new(), "t".into()), &[("options", "")]).await;
    let sets = b.c.texts("select column_name, character_set_name from information_schema.columns where table_schema = 'c_pb' and table_name = 't' and character_set_name = 'latin1'").await.unwrap();
    assert_eq!(sets.len(), 2, "{sets:?}");
}

#[tokio::test]
async fn partial_postgres() {
    let Some(p) = port("CASTORSIN_TEST_PG") else { return };
    let c = cfg(Engine::Postgres, p, "postgres", "");
    let mut k = Conn::open(&c, "", "").await.unwrap();
    all(&mut k, &["drop database if exists c_pa", "drop database if exists c_pb", "create database c_pa", "create database c_pb"]).await;
    let (mut a, mut b) = (Conn::open(&c, "", "c_pa").await.unwrap(), Conn::open(&c, "", "c_pb").await.unwrap());
    all(&mut a, &[
        "create table padre(id int primary key)",
        "create table t(id int not null, nueva text not null, serie serial, nombre varchar(60) not null, monto numeric(10,2) constraint uq unique, calc int generated always as (id * 2) stored, padre_id int constraint fk_t references padre(id) on delete cascade, otra int constraint ck check (otra <> 5), constraint t_pk primary key (id))",
        "comment on column t.nueva is 'la nueva'", "create index ix on t (nombre)", "create index ix_n on t (lower(nueva)) where id > 0",
        "create table falta(id serial constraint f_pk primary key, a varchar(9) not null default 'q', b int constraint ck_f check (b > 0), padre_id int constraint fk_f references padre(id), otra serial)",
        "comment on column falta.a is 'nota'", "comment on column falta.b is 'b'", "create index ix_f on falta (a)", "create index ix_b on falta (b)",
        "create schema lejos", "create table lejos.falta(id int, x int)",
    ]).await;
    all(&mut b, &[
        "create table padre(id int primary key)",
        "create table t(id int, vieja int, nombre varchar(40), monto numeric(10,2), padre_id int, otra varchar(5))", "create index kb on t (monto)",
        "create view v as select nombre, vieja from t",
        "insert into t values (1, 11, 'uno', 1.5, null, null), (2, 22, null, null, null, null)",
    ]).await;
    choose(&mut compare::Side { db: "c_pa", c: &mut a }, &mut compare::Side { db: "c_pb", c: &mut b }, &("lejos".into(), "falta".into()), &[("column", "x")]).await;
    let (first, some) = ([("column", "nueva"), ("index", "ix_n"), ("index", "kb"), ("column", "serie")], [("column", "id"), ("column", "a"), ("primary", "f_pk"), ("index", "ix_f")]);
    {
        // La vista de B sigue ahí al cambiar un campo que usa
        let (mut x, mut y) = (compare::Side { db: "c_pa", c: &mut a }, compare::Side { db: "c_pb", c: &mut b });
        choose(&mut x, &mut y, &("public".into(), "t".into()), &[("column", "otra")]).await;
        assert_eq!(y.c.texts("select count(*) from v").await.unwrap()[0][0].as_deref(), Some("2"));
    }
    b.exec("drop view v").await.unwrap();
    b.exec("create view v as select nombre from t").await.unwrap();
    partial(&mut a, "c_pa", &mut b, "c_pb", "public", &first, &some).await;
    assert_eq!(b.texts("select count(*) from v").await.unwrap()[0][0].as_deref(), Some("2"));
    b.exec("insert into falta (a) values ('z')").await.unwrap(); // con su propia secuencia
}

/// Un trigger de B toca lo recién copiado: se corrige lo elegido y no el resto. Y si la clave cambia de tipo, lo elegido ya no vale.
#[tokio::test]
async fn picks_hold() {
    use compare::*;
    let dir = tmp("elegidas");
    std::fs::create_dir(&dir).unwrap();
    let mut k = vec![];
    for n in ["a.db", "b.db"] {
        create_sqlite(dir.join(n)).unwrap();
        k.push(Conn::open(&cfg(Engine::Sqlite, 0, "", dir.join(n).to_str().unwrap()), "", "").await.unwrap());
    }
    let (mut b, mut a) = (k.pop().unwrap(), k.pop().unwrap());
    all(&mut a, &["create table t(id int primary key, v text)", "create table z(id int primary key)", "insert into t values (1, 'a'), (2, 'a'), (3, 'a')", "insert into z values (1)"]).await;
    all(&mut b, &["create table t(id int primary key, v text)", "create table z(id text primary key)", "insert into t values (2, 'b'), (9, 'b')", "insert into z values ('01')",
        "create trigger tr after insert on t when new.id = 3 begin update t set v = 'T' where id = 1; end"]).await;
    let say = |_: String| Ok(());
    let pick = |on: &[&str], off: &[&str]| Some(Pick { add: true, change: false, drop: false, on: on.iter().map(|s| s.to_string()).collect(), off: off.iter().map(|s| s.to_string()).collect() });
    let of = |name: &str, pick: Option<Pick>| [RowsOf { schema: "main".into(), name: name.into(), pick }];
    let (a, b) = (Side { db: "main", c: &mut a }, Side { db: "main", c: &mut b });
    macro_rules! side { ($s:expr) => { Side { db: $s.db, c: &mut *$s.c } }; }
    let s = shape(side!(a), side!(b), None).await.unwrap();
    let sch = s.tables[0].0.clone();
    let of = |n: &str, p| of(n, p).map(|r| RowsOf { schema: sch.clone(), ..r });
    sync(side!(a), side!(b), vec![], &of("t", pick(&[], &[])), None, &say).await.unwrap();
    let r: Vec<_> = b.c.texts("select id || v from t order by id").await.unwrap().into_iter().map(|r| r[0].clone().unwrap()).collect();
    assert_eq!(r, ["1a", "2b", "3a", "9b"]);
    let st: Vec<Stmt> = s.items.into_iter().flat_map(|i| i.stmts).collect();
    let m = sync(side!(a), side!(b), st, &of("z", pick(&[], &["[\"01\"]"])), None, &say).await.unwrap_err();
    assert!(m.contains("cambió de tipo"), "{m}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Filas elegidas una a una y por clase de diferencia, con clave compuesta y de texto.
pub(crate) async fn row_picks(a: &mut Conn, da: &str, b: &mut Conn, db: &str) {
    use compare::*;
    macro_rules! side { ($c:expr, $d:expr) => { Side { db: $d, c: &mut *$c } }; }
    let long = "ñ".repeat(650);
    let many = |v: &str| (0..900).map(|i| format!("({i}, 'k{i}', '{v}')")).collect::<Vec<_>>().join(",");
    for (c, l) in [
        (&mut *a, vec!["insert into comp values (1,'x','a1'),(1,'y','a2'),(2,'x','a3'),(2,'ñ\"','a4')".to_string(), format!("insert into txt values ('{long}','a'),('b','a')"), "insert into libre values (1),(2)".into(), format!("insert into muchas values {}", many("a"))]),
        (&mut *b, vec!["insert into comp values (1,'x','b1'),(1,'y','a2'),(2,'x','b3'),(8,'z','b8'),(9,'z','b9')".to_string(), format!("insert into txt values ('{long}','b'),('c','b')"), "insert into libre values (3)".into(), format!("insert into muchas values {}", many("b"))]),
    ] {
        all(c, &["create table comp(a int, b varchar(20), v varchar(20), primary key (a, b))", "create table txt(id varchar(700) primary key, v varchar(20))", "create table libre(x int)", "create table muchas(a int, b varchar(20), v varchar(20), primary key (a, b))"]).await;
        all(c, &l.iter().map(String::as_str).collect::<Vec<_>>()).await;
    }
    let sch = shape(side!(a, da), side!(b, db), None).await.unwrap().tables[0].0.clone();
    let get = |r: Vec<Vec<Option<String>>>| r.into_iter().map(|r| r.into_iter().flatten().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>();
    let set = |l: &[&String]| l.iter().map(|s| s.to_string()).collect::<std::collections::HashSet<_>>();
    let of = |name: &str, pick: Pick| [RowsOf { schema: sch.clone(), name: name.into(), pick: Some(pick) }];
    let say = |_: String| Ok(());

    let d = rows(side!(a, da), side!(b, db), &sch, "comp", None, None).await.unwrap();
    assert_eq!((d.add, d.change, d.drop, d.samples.len()), (1, 2, 2, 5));
    assert_eq!(rows(side!(a, da), side!(b, db), &sch, "comp", Some(1), None).await.unwrap().samples.len(), 2);
    let id = |x: &str, y: &str| {
        let s = d.samples.iter().find(|s| s.a.as_ref().or(s.b.as_ref()).is_some_and(|r| r[0].text().as_deref() == Some(x) && r[1].text().as_deref() == Some(y)));
        s.unwrap_or_else(|| panic!("{x} {y}: {d:#?}")).id.clone()
    };
    let r = sync(side!(a, da), side!(b, db), vec![], &of("comp", Pick { add: true, change: false, drop: false, on: set(&[&id("1", "x"), &id("9", "z")]), off: set(&[]) }), None, &say).await.unwrap();
    assert_eq!(r.rows, 3);
    let q = "select a, b, v from comp order by v";
    assert_eq!(get(b.texts(q).await.unwrap()), ["1 x a1", "1 y a2", "2 ñ\" a4", "2 x b3", "8 z b8"]);
    let off = || Pick { add: true, change: true, drop: true, on: set(&[]), off: set(&[&id("2", "x")]) };
    assert_eq!(sync(side!(a, da), side!(b, db), vec![], &of("comp", off()), None, &say).await.unwrap().rows, 1);
    assert_eq!(get(b.texts(q).await.unwrap()), ["1 x a1", "1 y a2", "2 ñ\" a4", "2 x b3"]);
    assert_eq!(sync(side!(a, da), side!(b, db), vec![], &of("comp", off()), None, &say).await.unwrap().rows, 0);

    // Una fila elegida que ya no es distinta: no se escribe nada, tampoco la estructura
    let (still, old) = (id("2", "x"), id("1", "x"));
    assert_eq!(rows(side!(a, da), side!(b, db), &sch, "comp", None, Some(&[still.clone(), old.clone()])).await.unwrap().gone, [old.clone()]);
    let add = || Stmt { phase: 5, sql: "alter table comp add nuevo int".into(), ..Default::default() };
    for (st, on, off) in [(vec![], vec![&old], vec![]), (vec![], vec![], vec![&old]), (vec![add()], vec![&still], vec![&old])] {
        let m = sync(side!(a, da), side!(b, db), st, &of("comp", Pick { add: true, change: true, drop: true, on: set(&on), off: set(&off) }), None, &say).await.unwrap_err();
        assert_eq!(m, "Las filas de «comp» cambiaron desde que las comparaste. Vuelve a comparar.");
    }
    assert!(b.texts("select nuevo from comp").await.is_err());
    // El mismo nombre de fila en los dos sentidos, aunque la clave vaya en otro orden
    all(a, &["create table orden(a int, b int, v int, primary key (a, b))", "insert into orden values (1, 2, 3)"]).await;
    all(b, &["create table orden(b int, a int, v int, primary key (b, a))", "insert into orden (a, b, v) values (1, 2, 4)"]).await;
    let one = rows(side!(a, da), side!(b, db), &sch, "orden", None, None).await.unwrap().samples[0].id.clone();
    let sb = shape(side!(b, db), side!(a, da), None).await.unwrap().tables[0].0.clone();
    assert_eq!(rows(side!(b, db), side!(a, da), &sb, "orden", None, None).await.unwrap().samples[0].id, one);

    // La clave larga llega entera aunque la muestra se recorte
    let d = rows(side!(a, da), side!(b, db), &sch, "txt", None, None).await.unwrap();
    let s = d.samples.iter().find(|s| s.status == "change").unwrap();
    assert!(s.id.contains(&long) && s.a.as_ref().unwrap()[0].text().unwrap().ends_with('…') && s.b.is_some());
    sync(side!(a, da), side!(b, db), vec![], &of("txt", Pick { add: false, change: false, drop: true, on: set(&[&s.id]), off: set(&[]) }), None, &say).await.unwrap();
    assert_eq!(get(b.texts("select v from txt").await.unwrap()), ["a"]);

    let d = rows(side!(a, da), side!(b, db), &sch, "muchas", Some(5000), None).await.unwrap();
    assert!(d.samples.len() == 900 && d.samples.iter().all(|s| s.b.is_some()));

    let none = || Pick { add: true, change: true, drop: false, on: set(&[]), off: set(&[]) };
    assert!(sync(side!(a, da), side!(b, db), vec![], &of("libre", none()), None, &say).await.unwrap_err().contains("solo se puede igualar entera"));
    assert_eq!(get(b.texts("select x from libre").await.unwrap()), ["3"]);

    // La orden llega de la interfaz como JSON; sin `pick`, la tabla entera
    let l: Vec<RowsOf> = serde_json::from_value(serde_json::json!([{ "schema": sch, "name": "comp" }, { "schema": sch, "name": "txt", "pick": { "add": true, "change": true, "drop": true, "on": [], "off": [] } }])).unwrap();
    sync(side!(a, da), side!(b, db), vec![], &l, None, &say).await.unwrap();
    for n in ["comp", "txt"] {
        let d = rows(side!(a, da), side!(b, db), &sch, n, None, None).await.unwrap();
        assert_eq!(d.add + d.change + d.drop, 0);
    }
}

/// Igualar solo una parte no pierde datos ni relaciones: o cabe entera, o se rechaza antes de tocar nada.
async fn guards(a: &mut Conn, da: &str, b: &mut Conn, db: &str) {
    use compare::*;
    macro_rules! side { ($c:expr, $d:expr) => { Side { db: $d, c: &mut *$c } }; }
    let e = b.engine();
    let (my, lite) = (e == Engine::Mysql, e == Engine::Sqlite);
    let trigger = |name: &str, on: &str, v: &str| match e {
        Engine::Mysql => vec![format!("create trigger {name} after insert on {on} for each row insert into bitacora values ('{v}')")],
        Engine::Sqlite => vec![format!("create trigger {name} after insert on {on} begin insert into bitacora values ('{v}'); end")],
        Engine::Postgres => vec![format!("create function f_{name}() returns trigger language plpgsql as $$ begin insert into bitacora values ('{v}'); return new; end $$"), format!("create trigger {name} after insert on {on} for each row execute function f_{name}()")],
    };
    let run = |l: &[&str], t: Vec<String>| l.iter().map(|s| s.to_string()).chain(t).collect::<Vec<_>>();
    let la = run(&[
        "create table bitacora(v varchar(20))",
        "create table libre(x int, v varchar(20), f float)", "insert into libre values (1, 'a', 0.1), (1, 'a', 0.1), (2, 'É', 1.5), (null, null, null)",
        "create table usa(id int primary key, d decimal(10,2), s varchar(20), g varchar(90))",
        "create table madre(id varchar(20) not null primary key)", "create table hija(id int primary key, m varchar(20), constraint fk_h foreign key (m) references madre(id))",
        "create table nueva(id int primary key, n int)", "insert into nueva values (1, 1), (2, 2)",
        "create table nieta(id int primary key, n int, constraint fk_n foreign key (n) references nueva(id))",
        "create table con_tr(id int primary key)", "insert into con_tr values (1)", "create view vista as select id from nueva",
    ], trigger("tr_a", "con_tr", "nuevo"));
    let lb = run(&[
        "create table bitacora(v varchar(20))",
        "create table libre(x int, v varchar(20), f float, nota varchar(20))", "insert into libre values (1, 'a', 0.1, 'n1'), (1, 'a', 0.1, 'n2'), (1, 'a', 0.1, 'n3'), (2, 'é', 1.5, 'n4'), (null, null, null, 'n5')",
        "create table usa(id int primary key, d decimal(10,4), s varchar(60), g varchar(30), vieja int)", "create index k_vieja on usa (vieja)",
        "create table madre(id int not null primary key)", "create table hija(id int primary key, m int, constraint fk_h foreign key (m) references madre(id))",
        "create table con_tr(id int primary key)",
        "create table sobra(id int primary key)", "create table ajena(id int primary key, s int, constraint fk_s foreign key (s) references sobra(id))",
    ], trigger("tr_b", "libre", "viejo"));
    for (c, l) in [(&mut *a, la), (&mut *b, lb)] {
        all(c, &l.iter().map(String::as_str).collect::<Vec<_>>()).await;
    }
    let s = shape(side!(a, da), side!(b, db), None).await.unwrap();
    let sch = s.tables[0].0.clone();
    let say = |_: String| Ok(());
    let item = |n: &str| s.items.iter().find(|i| i.name == n && ["table", "view"].contains(&i.kind)).unwrap_or_else(|| panic!("{n}"));
    let st = |l: &[&str]| l.iter().flat_map(|n| item(n).stmts.clone()).collect::<Vec<_>>();
    let of = |n: &str, pick: Option<Pick>| RowsOf { schema: sch.clone(), name: n.into(), pick };
    assert_eq!(s.notes.iter().any(|n| n.contains("«libre»")), my, "{:?}", s.notes);

    // Tipos que recortan
    let cut: Vec<_> = item("usa").diffs.iter().filter(|d| d.kind == "column").map(|d| (d.name.as_str(), d.loses)).collect();
    assert_eq!(cut, [("d", !lite), ("s", !lite), ("g", false), ("vieja", true)]);

    // Un campo que se va y deja su índice
    let only = [Only { schema: sch.clone(), name: "usa".into(), parts: vec![("column".into(), "vieja".into())] }];
    assert!(shape(side!(a, da), side!(b, db), Some(&only)).await.unwrap_err().contains("«vieja»"));

    // Relaciones que quedarían rotas
    let need = item("nieta").diffs.iter().find_map(|d| d.needs.clone());
    assert_eq!(need, Some(Need::new("table", &sch, "nueva")), "{:?}", item("nieta").diffs);
    assert!(item("hija").diffs.iter().all(|d| d.needs.is_none()));
    for (l, x, y) in [(&["nieta"][..], "«nieta»", "«nueva»"), (&["sobra"], "«ajena»", "«sobra»"), (&["madre"], "hija.m", "madre.id"), (&["hija"], "hija.m", "madre.id")] {
        if lite && x == "hija.m" {
            continue; // SQLite no exige tipos iguales
        }
        let m = sync(side!(a, da), side!(b, db), st(l), &[], None, &say).await.unwrap_err();
        assert!(m.contains(x) && m.contains(y) && m.contains("No se cambió nada"), "{l:?}: {m}");
    }
    // Si aun así falla a medias, la relación vuelve
    if my {
        let bad = Stmt { phase: 5, sql: "alter table no_existe add x int".into(), ..Default::default() };
        let m = sync(side!(a, da), side!(b, db), st(&["madre", "hija"]).into_iter().filter(|s| s.phase == 0).chain([bad]).collect(), &[], None, &say).await.unwrap_err();
        assert!(m.contains("Se aplicaron 1 de 2 cambios") && !m.contains("Tampoco"), "{m}");
        assert_eq!(schema::fks(b, &schema::TableRef { db: db.into(), schema: sch.clone(), name: "hija".into() }).await.unwrap().len(), 1);
        let m = sync(side!(a, da), side!(b, db), st(&["vista"]), &[], None, &say).await.unwrap_err();
        assert!(m.contains("Se aplicaron 0 de 1 cambios"), "{m}");
    }
    sync(side!(a, da), side!(b, db), st(&["madre", "hija", "sobra", "ajena"]), &[], None, &say).await.unwrap();

    // Filas elegidas de una tabla que nacería sin su clave
    let only = [Only { schema: sch.clone(), name: "nueva".into(), parts: vec![("column".into(), "n".into())] }];
    let part = shape(side!(a, da), side!(b, db), Some(&only)).await.unwrap().items.remove(0).stmts;
    let id = rows(side!(a, da), side!(b, db), &sch, "nueva", None, None).await.unwrap().samples[0].id.clone();
    let pick = || Pick { add: false, change: false, drop: false, on: [id.clone()].into(), off: Default::default() };
    let m = sync(side!(a, da), side!(b, db), part, &[of("nueva", Some(pick()))], None, &say).await.unwrap_err();
    assert!(m.contains("«id»") && m.contains("No se cambió nada"), "{m}");
    assert!(b.texts("select * from nueva").await.is_err());
    sync(side!(a, da), side!(b, db), st(&["nueva", "nieta"]), &[of("nueva", Some(pick()))], None, &say).await.unwrap();
    assert_eq!(b.texts("select id from nueva").await.unwrap().len(), 1);

    // Sin clave: solo se tocan las copias que sobran y las que faltan
    let d = rows(side!(a, da), side!(b, db), &sch, "libre", None, None).await.unwrap();
    assert_eq!((d.add, d.drop, d.same, d.loses), (1, 2, 3, vec!["nota".to_string()]));
    sync(side!(a, da), side!(b, db), vec![], &[of("libre", None)], None, &say).await.unwrap();
    let r: Vec<_> = b.texts("select v, nota from libre").await.unwrap();
    let with = |v: Option<&str>| r.iter().filter(|r| r[0].as_deref() == v && r[1].is_some()).count();
    assert_eq!((r.len(), with(Some("a")), with(None), with(Some("É"))), (4, 2, 1, 0), "{r:?}");
    let d = rows(side!(a, da), side!(b, db), &sch, "libre", None, None).await.unwrap();
    assert_eq!((d.add + d.drop, d.loses.len()), (0, 0));
    let q = "select v from bitacora";
    assert_eq!(b.texts(q).await.unwrap().len(), my as usize, "un trigger que ya estaba solo se ejecuta en MySQL");

    // Un trigger nuevo no se ejecuta con las filas copiadas, y el que ya estaba sigue ahí
    b.exec("delete from bitacora").await.unwrap();
    let t = s.items.iter().filter(|i| i.name.contains("tr_a")).flat_map(|i| i.stmts.clone()).collect();
    sync(side!(a, da), side!(b, db), t, &[of("con_tr", None)], None, &say).await.unwrap();
    assert!(b.texts(q).await.unwrap().is_empty());
    all(b, &["insert into con_tr values (7)", "insert into libre values (7, 'z', 1, 'z')"]).await;
    assert_eq!(b.texts(q).await.unwrap().len(), 2);
}

#[tokio::test]
async fn guards_sqlite() {
    let dir = tmp("cuidado");
    std::fs::create_dir(&dir).unwrap();
    let mut k = vec![];
    for n in ["a.db", "b.db"] {
        create_sqlite(dir.join(n)).unwrap();
        k.push(Conn::open(&cfg(Engine::Sqlite, 0, "", dir.join(n).to_str().unwrap()), "", "").await.unwrap());
    }
    let (mut b, mut a) = (k.pop().unwrap(), k.pop().unwrap());
    guards(&mut a, "main", &mut b, "main").await;
    drop((a, b));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn guards_servers() {
    for (e, k, user) in [(Engine::Mysql, "CASTORSIN_TEST_MYSQL", "root"), (Engine::Postgres, "CASTORSIN_TEST_PG", "postgres")] {
        let Some(p) = port(k) else { continue };
        let c = cfg(e, p, user, "");
        let mut k = Conn::open(&c, "", "").await.unwrap();
        all(&mut k, &["drop database if exists c_ga", "drop database if exists c_gb", "create database c_ga", "create database c_gb"]).await;
        let (mut a, mut b) = (Conn::open(&c, "", "c_ga").await.unwrap(), Conn::open(&c, "", "c_gb").await.unwrap());
        guards(&mut a, "c_ga", &mut b, "c_gb").await;
    }
}

/// Vistas que dependen de otras, secuencias y tipos nuevos en PostgreSQL.
#[tokio::test]
async fn postgres_order() {
    use compare::*;
    let Some(p) = port("CASTORSIN_TEST_PG") else { return };
    let c = cfg(Engine::Postgres, p, "postgres", "");
    let mut k = Conn::open(&c, "", "").await.unwrap();
    all(&mut k, &["drop database if exists c_oa", "drop database if exists c_ob", "create database c_oa", "create database c_ob"]).await;
    let (mut a, mut b) = (Conn::open(&c, "", "c_oa").await.unwrap(), Conn::open(&c, "", "c_ob").await.unwrap());
    all(&mut a, &["create table t(id serial primary key, n int)", "insert into t (n) values (1), (2)", "create view v1 as select id, n, n + 1 as m from t", "create view v2 as select id from v1",
        "create type tono as enum ('a','b')", "create table u(id int primary key, x tono, y tono[])"]).await;
    all(&mut b, &["create table t(id serial primary key, n int)", "insert into t (n) select g from generate_series(1, 9) g", "create view v1 as select id, n from t", "create view v2 as select id from v1", "create table u(id int primary key)"]).await;
    macro_rules! side { ($c:expr, $d:expr) => { Side { db: $d, c: &mut $c } }; }
    let s = shape(side!(a, "c_oa"), side!(b, "c_ob"), None).await.unwrap();
    let st = |k: &str| s.items.iter().filter(|i| i.kind == k).flat_map(|i| i.stmts.clone()).collect::<Vec<_>>();
    let say = |_: String| Ok(());
    let need = Some(Need::new("type", "", "tono"));
    assert!(s.items.iter().find(|i| i.name == "u").unwrap().diffs.iter().all(|d| d.needs == need), "{:?}", s.items);
    let m = sync(side!(a, "c_oa"), side!(b, "c_ob"), st("table"), &[], None, &say).await.unwrap_err();
    assert!(m.contains("«u.x»") && m.contains("«tono»"), "{m}");
    sync(side!(a, "c_oa"), side!(b, "c_ob"), st("view"), &[], None, &say).await.unwrap();
    sync(side!(a, "c_oa"), side!(b, "c_ob"), [st("table"), st("type")].concat(), &whole(&[("public".into(), "t".into())]), None, &say).await.unwrap();
    assert!(shape(side!(a, "c_oa"), side!(b, "c_ob"), None).await.unwrap().items.is_empty());
    // La secuencia iba por el 9 y no retrocede
    assert_eq!(b.texts("insert into t (n) values (0) returning id").await.unwrap()[0][0].as_deref(), Some("10"));
}
