// node pick.test.mjs
import assert from 'node:assert/strict'
import { along, carried, carry, every, flipped, picked, rowOn, setKind, setRow, wire } from './src/pick.js'

const d = { add: 3, change: 2, drop: 1 }, a = { id: '[1]', status: 'add' }, x = { id: '[9]', status: 'drop' }
let p = every(true)
assert.equal(wire(p), null)
p = setRow(p, a, false)
assert.equal(rowOn(p, a), false); assert.deepEqual(picked(p, d), { add: 2, change: 2, drop: 1 })
assert.deepEqual(wire(p), { add: true, change: true, drop: true, on: [], off: ['[1]'] })
assert.equal(wire(setRow(p, a, true)), null)
p = setRow(every(false), x, true)
assert.deepEqual(picked(p, d), { add: 0, change: 0, drop: 1 }); assert.deepEqual(wire(p).on, ['[9]'])
assert.deepEqual(picked(setKind(p, 'drop', false), d), { add: 0, change: 0, drop: 0 })
assert.deepEqual(flipped(setRow({ ...every(true), drop: false }, a, false)), { add: false, change: true, drop: true, on: {}, off: { '[1]': 'drop' } })

const t = [
  { kind: 'column', name: 'id', a: '`id` int NOT NULL AUTO_INCREMENT', b: null },
  { kind: 'column', name: 'correo', a: '`correo` varchar(20)', b: null },
  { kind: 'column', name: 'viejo', a: null, b: '`viejo` int' },
  { kind: 'primary', name: '', a: 'PRIMARY KEY (`id`)', b: null },
  { kind: 'index', name: 'ix', a: 'KEY `ix` (`correo`)', b: null },
  { kind: 'index', name: 'ix_viejo', a: null, b: 'KEY `ix_viejo` (`viejo`)' },
  { kind: 'fk', name: 'f', a: 'CONSTRAINT `f` FOREIGN KEY (`otro`) REFERENCES `t` (`id`)', b: null },
  { kind: 'column', name: 'correo_2', a: '`correo_2` int', b: null },
]
const go = (i, v) => along(t, i, v).sort()
assert.deepEqual(go(4, true), [1, 4]); assert.deepEqual(go(4, false), [4])
assert.deepEqual(go(1, false), [1, 4]); assert.deepEqual(go(1, true), [1])
assert.deepEqual(go(0, true), [0, 3]); assert.deepEqual(go(3, false), [0, 3])
assert.deepEqual(go(2, true), [2, 5]); assert.deepEqual(go(5, false), [2, 5]); assert.deepEqual(go(5, true), [5])
assert.deepEqual(go(6, true), [6]); assert.deepEqual(go(7, false), [7])
// Índice y clave foránea de MySQL van juntos
const m = [{ kind: 'fk', name: 'f', a: 'CONSTRAINT `f` FOREIGN KEY (`c`) REFERENCES `t` (`id`)', b: null }, { kind: 'index', name: 'f', a: 'KEY `f` (`c`)', b: null }]
assert.deepEqual(along(m, 0, true), [0, 1]); assert.deepEqual(along(m, 1, true), [1])
const mb = m.map((d) => ({ ...d, a: null, b: d.a }))
assert.deepEqual(along(mb, 1, true), [1, 0]); assert.deepEqual(along(mb, 0, true), [0])
// Invertir: quitar un campo arrastra su índice
const back = (l) => l.map((d) => ({ ...d, a: d.b, b: d.a }))
const T = (o) => ({ kind: 'table', schema: '', name: 'k', status: 'change', rows: null, all: false, ...o })
const names = (o, r) => o.diffs.filter((_, i) => r.on[i]).map((d) => d.kind + d.name)
{
  const o = T({ diffs: back(t) }), r = carry(carried([T({ diffs: t, on: t.map((d) => d.name === 'correo') })]), o)
  assert.deepEqual([names(o, r), r.more.map((d) => d.name)], [['columncorreo', 'indexix'], ['ix']])
}
{ // Entre motores cambian el esquema, las mayúsculas y los nombres de las claves; lo desconocido no se marca
  const d = [{ kind: 'primary', name: '', a: 'PRIMARY KEY (`id`)', b: null }, { kind: 'fk', name: 'f', a: 'CONSTRAINT `f` FOREIGN KEY (`C`) REFERENCES `t` (`id`)', b: null }, { kind: 'column', name: 'x', a: '`x` int', b: null }]
  const m = carried([T({ name: 'Cliente', diffs: d, on: [true, true, false] })])
  const o = T({ schema: 'public', name: 'cliente', diffs: [{ kind: 'primary', name: 'cliente_pkey', a: null, b: 'PRIMARY KEY (id)' }, { kind: 'fk', name: 'fk_0', a: null, b: 'FOREIGN KEY ("c") REFERENCES t(id)' }, { kind: 'column', name: 'x', a: null, b: 'x int' }, { kind: 'check', name: 'nuevo', a: null, b: 'CHECK (x)' }] })
  assert.deepEqual(carry(m, o).on, [true, true, false, false])
  assert.deepEqual(carry(m, T({ name: 'otra', diffs: d })).on, [false, false, false])
  assert.equal(carry(m, T({ name: 'otra', diffs: [], status: 'drop' })).all, false)
}
{ // Una tabla nueva a medias queda sin marcar al revés, y la vuelta recupera lo elegido
  const on = t.map((d) => d.name !== 'correo_2')
  const m1 = carried([T({ status: 'add', diffs: t, on, rows: setKind(every(true), 'drop', false) })])
  assert.equal(carry(m1, T({ status: 'drop', diffs: back(t) })).all, false)
  const drop = (all) => T({ status: 'drop', diffs: back(t), on: t.map(() => all), all })
  const m2 = carried([drop(false)], m1)
  assert.deepEqual([carry(m2, T({ status: 'add', diffs: t })).on, m2.get('table|k').rows], [on, setKind(every(true), 'drop', false)])
  assert.equal(carry(carried([drop(true)], m1), T({ status: 'add', diffs: t })).all, true)
}
console.log('elección: bien')
