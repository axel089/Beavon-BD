// node suggest.test.mjs
import assert from 'node:assert/strict'
import { suggest, name } from './src/suggest.js'

const T = (name, cols, fks = [], schema = '') => ({ schema, name, view: false, cols: cols.split(' ').map((c) => [c, 'int']), fks })
const tables = [
  T('clientes', 'id nombre ciudad'),
  T('pedidos', 'id cliente_id total', [{ cols: ['cliente_id'], schema: 'tienda', table: 'clientes', refs: ['id'] }]),
  T('Mi tabla', 'orden a'),
]
const at = (s, o = {}) => suggest({ text: s.replace('|', ''), pos: s.indexOf('|'), engine: 'mysql', db: 'tienda', tables, dbs: ['tienda', 'otra'], ...o })
const has = (s, ...w) => { const r = at(s), l = r?.options.map((x) => x.apply) ?? []; for (const x of w) assert(l.includes(x), `${s}: falta ${x} en ${l.slice(0, 12)}`); return l }
const not = (s, ...w) => { const l = at(s)?.options.map((x) => x.apply) ?? []; for (const x of w) assert(!l.includes(x), `${s}: sobra ${x}`) }

assert.deepEqual(at('select c.| from clientes c').options.map((x) => x.label), ['id', 'nombre', 'ciudad'])
assert.deepEqual(at("select ';', c.no| from clientes as c; select 1 from pedidos c").options.map((x) => x.label), ['id', 'nombre', 'ciudad'])
has('select * from cli|', 'clientes', '`Mi tabla`', 'otra')
has('select * from `Mi|`', '`Mi tabla`'); assert.equal(at('select * from `Mi|`').eat, 1)
assert.equal(at('select * from pedidos p join |').options.find((x) => x.boost === 9).label, 'clientes')
has('select * from pedidos p join clientes c on |', 'p.cliente_id = c.id')
has('select * from clientes c join pedidos p o|', 'ON p.cliente_id = c.id')
has('select i| from clientes c join pedidos p on c.id = p.cliente_id', 'c.id', 'p.id', 'nombre', 'total')
has('select * from pedidos where total > 3 and to|', 'total'); not('select * from pedidos where to|', 'nombre')
has('select * from clientes c where exists (select 1 from pedidos p where p.cliente_id = ci|)', 'ciudad', 'total')
has('select id from clientes union select to| from pedidos', 'total'); not('select id from clientes union select to| from pedidos', 'ciudad')
assert.deepEqual(at('insert into tienda.pedidos (to|)').options.map((x) => x.label), ['id', 'cliente_id', 'total'])
has('with x as (select 1) select * from x|', 'x'); has('update clientes set ci|', 'ciudad'); has('select `or|` from `Mi tabla`', '`orden`')
assert.equal(at('select * from otra.|').load, 'otra')
assert.deepEqual(at('select * from otra.|', { other: { otra: [T('zeta', 'q')] } }).options.map((x) => x.apply), ['zeta'])
assert.deepEqual(at('select z.| from otra.zeta z', { other: { otra: [T('zeta', 'q')] } }).options.map((x) => x.apply), ['q'])
for (const s of ["select 'cli|", 'select 1 -- cli|', 'select 12|', 'select * from clientes c|', 'select id as n|', 'select |', '/* cli|', "select 'it''s|'", 'select 1;|']) assert.equal(at(s), null, s)
assert(at('sel|').words)
const pg = (s) => at(s, { engine: 'postgres', tables: [T('Raro', 'Uno dos', [], 'public'), T('ventas', 'x', [], 'caja')] }).options.map((x) => x.apply)
assert(pg('select * from r|').includes('"Raro"') && pg('select * from v|').includes('caja.ventas'))
assert.deepEqual([pg('select * from caja.|'), pg('select "Raro".| from "Raro"'), pg('select $$ ; $$, v.| from caja.ventas v')], [['ventas'], ['"Uno"', 'dos'], ['x']])
assert.equal(at('select * from [Mi| ', { engine: 'sqlite' }).options.some((x) => x.apply === '"Mi tabla"'), true)
assert.deepEqual([name('mysql', 'order'), name('postgres', 'Ab'), name('mysql', 'Ab'), name('sqlite', 'año')], ['`order`', '"Ab"', 'Ab', 'año'])

const many = Array.from({ length: 600 }, (_, i) => T(`tabla_${i}`, Array.from({ length: 20 }, (_, j) => `campo_${i}_${j}`).join(' ')))
const long = 'select 1 from tabla_3 where campo_3_1 = 5;\n'.repeat(900)
const t = performance.now(); for (let i = 0; i < 20; i++) at(`${long}select ca|`, { tables: many }); const ms = (performance.now() - t) / 20
assert(ms < 60, `lento: ${ms}`)
console.log('bien', ms.toFixed(1), 'ms con 600 tablas y 12.000 columnas')
