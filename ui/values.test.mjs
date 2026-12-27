// node values.test.mjs
import assert from 'node:assert/strict'
import { cells, dateOf, imageOf, imageUrl, lengthOf, retype, sheet, typeJoin, typeParts } from './src/values.js'

assert.deepEqual(cells('a\tb\r\n1\t"x ""y""\nz"\r\n'), [['a', 'b'], ['1', 'x "y"\nz']])
assert.deepEqual(cells('"a" b\t\n\t'), [['"a" b', ''], ['', '']])
assert.deepEqual(cells('"sin cerrar'), [['"sin cerrar']])
assert.deepEqual(cells('uno'), [['uno']])
for (const [t, ty, want] of [['1.234,50', 'decimal(10,2)', '1234.50'], ['1,234.50', 'numeric', '1234.50'], ['12,5', 'double', '12.5'], ['1,234', 'int', '1,234'], [' 7 ', 'int', '7'], ['1.234,50', 'varchar(9)', '1.234,50'],
  ['24/12/2026', 'date', '2026-12-24'], ['1/2/2026 10:30', 'datetime', '2026-02-01 10:30'], ['12/24/2026', 'date', '2026-12-24'], ['2026-01-02', 'date', '2026-01-02'], ['24/12/2026', 'text', '24/12/2026']]) assert.equal(sheet(t, ty), want)
const png = '89504e470d0a1a0a' + '00'.repeat(20)
assert.equal(imageOf({ b: png, len: 28 }).type, 'png')
assert.match(imageUrl({ b: png, len: 28 }), /^data:image\/png;base64,iVBORw0KGgo/)
assert.equal(imageUrl({ b: png, len: 99 }), undefined)
assert.equal(imageOf({ b: '424d' + '00'.repeat(30), len: 32 }), undefined)
assert.equal(imageUrl('data:image/svg+xml;base64,AAAA'), undefined)
assert.match(dateOf({ n: '1700000000000000' }), /1[45] nov 2023/)
assert.equal(dateOf(null), null)
assert.equal(dateOf('hola'), 'hola')
// Longitud: lo que devuelven los catálogos se parte y se vuelve a juntar sin cambiar nada
for (const x of ['varchar(255)', 'int(11) unsigned zerofill', 'bigint(20)', 'tinyint(1)', 'decimal(10,2) unsigned', "enum('a','b (c)','d,''e')", "set('x','y(z)')", 'datetime(6)', 'double(8,2)', 'year(4)',
  'character varying(50)', 'character varying(20)[]', 'character(1)', 'numeric(10,2)', 'numeric(3,-1)', 'bit varying(5)', 'timestamp(3) without time zone', 'timestamp(3) without time zone[]', 'time(0) with time zone',
  'interval(3)', 'interval day to second(3)', 'vector(1536)', '"MiTipo"', 'geometry(Point,4326)', 'double precision', 'text[]', '']) assert.equal(typeJoin(...typeParts(x)), x)
assert.deepEqual(typeParts('int(11) unsigned'), ['int unsigned', '11'])
/** Escribe en la casilla «Tipo» letra a letra, como la pantalla. */
const typed = (from, ...words) => words.reduce((ty, w) => [...w].reduce((t, _, i) => retype(t, w.slice(0, i + 1)), ty), from)
for (const w of ['int', 'text', 'decimal', 'numeric', 'enum', 'timestamp', 'datetime', 'uuid', 'bigint unsigned', 'float', 'float8', 'year', 'interval', 'inet']) {
  assert.equal(typed('varchar(255)', w), w)
  assert.equal(typed(retype('varchar(255)', ''), w), w)
}
assert.equal(typed('varcha(100)', 'varchar'), 'varchar(100)')
assert.equal(['varcha', 'varch', 'varcha', 'varchar'].reduce(retype, 'varchar(100)'), 'varchar(100)')
assert.equal(retype('varchar(100)', 'char'), 'char(100)')
assert.equal(typed('varchar(255)', 'estado'), 'estado')
assert.equal([...' unsigned'].reduce((ty, c) => retype(ty, typeParts(ty)[0] + c), 'int(11)'), 'int(11) unsigned')
assert.equal(retype('numeric(3,-1)', 'decimal'), 'decimal(3,-1)')
assert.equal(retype('varchar(255)', 'tinyint(1)'), 'tinyint(1)')
assert.equal(retype('datetime(6)', 'timestamp'), 'timestamp(6)')
assert.equal(retype('decimal(10,2)', 'float'), 'float')
// Todos los tipos de la lista TYPES de dialogs.jsx
const LABELS = { 'Longitud': ['varchar(255)'], 'Cifras, decimales': ['decimal(10,2)', 'numeric(10,2)', 'NUMERIC'], 'Valores': ["enum('a','b')"], 'Decimales de segundo': ['datetime', 'timestamp', 'timestamptz'],
  '': ['int', 'bigint', 'tinyint(1)', 'text', 'double', 'date', 'json', 'blob', 'integer', 'boolean', 'double precision', 'uuid', 'jsonb', 'bytea', 'INTEGER', 'TEXT', 'REAL', 'BLOB'] }
for (const [label, types] of Object.entries(LABELS)) for (const t of types) assert.equal(lengthOf(t), label, t)
console.log('valores: bien')
