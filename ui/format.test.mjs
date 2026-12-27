// node format.test.mjs
import assert from 'node:assert/strict'
import { format } from './src/format.js'
import { lex } from './src/suggest.js'

const is = (s, want, e = 'mysql') => assert.equal(format(s, e), want)
is("select a,b.c, count(*) n from t left join b on b.id=t.b_id and b.x>=-1 where a between 1 and 2 and c in (1,2) or d='x  y' group by a order by a desc limit 5;select 1",
  "SELECT a,\n  b.c,\n  count(*) n\nFROM t\nLEFT JOIN b ON b.id = t.b_id\n  AND b.x >= -1\nWHERE a BETWEEN 1 AND 2\n  AND c IN (1, 2)\n  OR d = 'x  y'\nGROUP BY a\nORDER BY a DESC\nLIMIT 5;\n\nSELECT 1")
is('select * from (select id from t where a=1) x where exists (select 1)', 'SELECT *\nFROM (\n    SELECT id\n    FROM t\n    WHERE a = 1\n  ) x\nWHERE EXISTS (\n    SELECT 1\n  )')
is('update t set a=1,b=:b where id=2', 'UPDATE t\nSET a = 1,\n  b = :b\nWHERE id = 2')
is("insert into t(a,b) values (1,'a;b'),(2,null)", "INSERT INTO t(a, b)\nVALUES (1, 'a;b'),\n  (2, NULL)")
is('select a::int, b->>\'x\' from t where a is distinct from b for update', "SELECT a::int,\n  b ->> 'x'\nFROM t\nWHERE a IS DISTINCT FROM b\nFOR UPDATE", 'postgres')
is('select 1 -- uno\nfrom t', 'SELECT 1 -- uno\nFROM t')
is("select a<->b, a@>b, a->>'x', a!=b, a||b, a::text[], a<-1 from t", "SELECT a <-> b,\n  a @> b,\n  a ->> 'x',\n  a != b,\n  a || b,\n  a::text[],\n  a < -1\nFROM t", 'postgres')
assert.equal(format('create procedure p() begin select 1; end', 'mysql'), null)
// Nunca cambia lo que dice: las mismas piezas en el mismo orden, y dar formato dos veces da lo mismo
for (const e of ['mysql', 'postgres', 'sqlite']) for (const s of [
  "select case when a=1 and b=2 then 'x' else 'y' end z, -5, a-1, a - -1 from t /* c */ where x like '%a%' -- fin",
  'with x as (select 1 as a), y as (select * from x) select * from x join y using(a) union all select 2', 'select "a b", `c` from "T" where :p is null or a<>:p and b!=3;', "select e'\\n', 1.5e3, arr[1:2], @v, a||b from s.t",
  'create table t(id int primary key, a varchar(20) not null default \'x\')', 'select left(a,2), if(a,1,2), replace(a, b, c) from t',
]) {
  const f = format(s, e), k = (x) => lex(x, e).map((p) => (p.k === 'w' ? p.up : p.v.trimEnd()))
  assert.deepEqual(k(f), k(s), f)
  assert.equal(format(f, e), f)
}
// Consultas de verdad, cada una en su motor
is("insert into t set a=1,b=2 on duplicate key update a=values(a), b=b+1", 'INSERT INTO t\nSET a = 1,\n  b = 2\nON DUPLICATE KEY UPDATE a = VALUES(a),\n  b = b + 1')
is('insert into t(a) values(1) on conflict(a) do update set b=excluded.b where t.b<3', 'INSERT INTO t(a)\nVALUES (1)\nON CONFLICT (a) DO UPDATE\nSET b = excluded.b\nWHERE t.b < 3', 'postgres')
is('create table t(id int primary key, a decimal(10,2) default 0, foreign key (a) references b(id) on delete set null on update cascade)', 'CREATE TABLE t (\n  id int PRIMARY KEY,\n  a decimal(10, 2) DEFAULT 0,\n  FOREIGN KEY (a) REFERENCES b(id) ON DELETE SET NULL ON UPDATE CASCADE\n)')
is("select replace(a,'x','y'), if(b,1,2), left(c,2) from t where v between -1 and +5", "SELECT REPLACE(a, 'x', 'y'),\n  IF(a, 1, 2),\n  LEFT(c, 2)\nFROM t\nWHERE v BETWEEN -1 AND +5".replace('IF(a', 'IF(b'))
is('set @a := 1; alter table t add column z int, drop column w; grant select, update on t to u', 'SET @a := 1;\n\nALTER TABLE t ADD COLUMN z int, DROP COLUMN w;\n\nGRANT SELECT, UPDATE ON t TO u')
is('select a.end, b.view from view a, s.offset b', 'SELECT a.end,\n  b.view\nFROM view a, s.offset b') // en Linux, MySQL distingue mayúsculas en las tablas
is("select u&'d\\0061t' from t", "SELECT u&'d\\0061t'\nFROM t", 'postgres')
assert.equal(format('begin\n x := 1; end', 'postgres'), null)
assert.notEqual(format('begin; update t set a=1; commit', 'postgres'), null)
const REAL = [['mysql',"select c.nombre, sum(p.cantidad*pr.precio) as total from pedidos p inner join clientes c on c.id=p.cliente_id inner join productos pr on pr.id=p.producto_id where p.estado<>'cancelado' and (c.ciudad='Lima' or c.ciudad is null) group by c.id,c.nombre having sum(p.cantidad)>3 order by total desc, c.nombre limit 10 offset 5"],
['postgres',"insert into t(a,b) values(1,2) on conflict(a) do update set b=excluded.b, c = now() where t.b<3 returning id, a"],
['mysql',"insert into t set a=1,b=2 on duplicate key update a=values(a), b=b+1"],
['mysql',"delete p from pedidos p join clientes c on c.id=p.cliente_id where c.id=3"],
['postgres',"with recursive x(n) as (select 1 union all select n+1 from x where n<5) select n, row_number() over (partition by a order by b desc rows between unbounded preceding and current row) from x"],
['mysql',"create table if not exists clientes(id int primary key auto_increment, nombre varchar(80) not null default 'x', alta datetime default current_timestamp on update current_timestamp, constraint fk foreign key (a) references b(id) on delete set null on update cascade)"],
['mysql',"select case when a>1 then 'x' when b is null then 'y' else (select max(z) from t2 where q=1) end as c, if(a,b,c), group_concat(distinct a order by b separator ',') from t use index (i) where x in (select id from y where z between 1 and 3 and w=2) and not exists(select 1 from k)"],
['postgres',"select a::date, extract(year from fecha), substring(a from 1 for 3), trim(both ' ' from b), '{\"a\":1}'::jsonb->'a', arr[1], x at time zone 'UTC', interval '1 day', $$a b$$ from t where a ~* '^x' and b @> array[1,2] and c is not distinct from d for update skip locked"],
['mysql',"set @a := 1, @b=2; set names utf8mb4; update a join b on a.id=b.id set a.x=b.y where a.z=1; alter table t add column z int after y, drop column w; drop table if exists x; show tables; use db1"],
['mysql',"select replace(a,'x','y'), left(b,2), insert(a,1,2,'x') from t # hola\nwhere a=1 /* bloque\n dos */ and b=2;\n\n-- final\nselect 2"],
['sqlite',"select * from t where a=1 union select * from u order by 1; pragma table_info(t); insert or replace into t values (1,'a')"],
['postgres',"select count(*) filter (where a>1), array_agg(x order by y), a.b.c from s.t cross join lateral (select 1) z left join lateral f(x) on true group by grouping sets ((a),(b)); grant select, update on t to u; create index i on t(a, b) where c is null; truncate t; explain analyze select 1"],
['mysql',"select * from a, b where a.id=b.id and a.fecha>='2024-01-01' and a.v between -1 and +5 or a.x=-b.y order by field(a.e,'x','y'), rand()"],
['mysql',"select SQL_CALC_FOUND_ROWS * from t where a like '%x%' limit 5, 10"],['mysql',"merge"],['mysql',"-- solo\n"],['mysql',"select 1;;"],['mysql',"create view v as select a,b from t where x=1"]]
for (const [e, s] of REAL) {
  const f = format(s, e), k = (x) => lex(x, e).map((p) => (p.k === 'w' ? p.up : p.v.trimEnd()))
  assert.deepEqual(k(f), k(s), f)
  assert.equal(format(f, e), f)
}
console.log('formato: bien')
