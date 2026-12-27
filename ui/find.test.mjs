// node find.test.mjs
import assert from 'node:assert/strict'
import { hit, match, parse, search } from './src/find.js'
const T = (...l) => l.map((name) => ({ name }))
const label = (t) => (t.schema ? `${t.schema}.${t.name}` : t.name)
const dbs = Array.from({ length: 100 }, (_, i) => ({ db: `empresa_${i}`, name: `empresa_${i}`, tables: T('clientes', 'CuentaContable', 'Artículos', 'user', 'auth_user', 'user_groups') }))
const at = [{ name: 'Local', dbs }, { name: 'Clientes viejos', dbs: [] }, { name: 'Archivo', dbs: [{ db: 'main', name: '', tables: T('cliente_x') }] }]
const go = (b, t, max) => { const r = search(parse(b), parse(t), at, label, max); return [r.list.map((c) => c.name).join(), r.list.flatMap((c) => c.dbs).length, r.list.flatMap((c) => c.dbs.flatMap((d) => d.tables)).length, r.more] }
assert.deepEqual(go('', 'cuenta'), ['Local', 100, 100, 0])
assert.deepEqual(go('', 'cuenta', 30), ['Local', 30, 30, 70])
assert.deepEqual(go('empresa_77', 'cuenta'), ['Local', 1, 1, 0])
assert.deepEqual(go('empresa_77', ''), ['Local', 1, 0, 0])
assert.deepEqual(go('empresa_77', 'user'), ['Local', 1, 3, 0])
assert.deepEqual(go('empresa_77', '"user"'), ['Local', 1, 1, 0], 'una sola tabla de una sola BD')
assert.deepEqual(go('empresa_77', '"user"; clientes;'), ['Local', 1, 2, 0], 'dos tablas a la vez')
assert.deepEqual(go('"empresa_7"; empresa_33', 'ARTICULOS'), ['Local', 2, 2, 0])
assert.deepEqual(go('archivo', 'cliente'), ['Archivo', 1, 1, 0], 'un archivo SQLite se llama como su conexión')
assert.deepEqual(go('clientes', ''), ['Clientes viejos', 0, 0, 0])
assert.deepEqual(go('nada', ''), ['', 0, 0, 0]); assert.deepEqual(go('', 'nada'), ['', 0, 0, 0])
const twin = [{ name: 'prod', dbs: [{ name: 'ventas', tables: [{ schema: 'public', name: 'user' }, { schema: 'audit', name: 'user' }] }] }, { name: 'pruebas', dbs: [{ name: 'ventas', tables: [] }] }]
assert.deepEqual(search(parse('prod ventas'), [], twin, label).list.map((c) => c.name), ['prod'], 'la misma BD en dos conexiones')
assert.equal(search([], parse('"public.user"'), twin, (t) => (t.schema === 'public' ? t.name : label(t))).list[0].dbs[0].tables.length, 1)
assert.deepEqual([parse(' ; "" ;'), parse('"')], [[], []])
assert(hit(parse('user', true), 'User') && !hit(parse('user', true), 'users') && hit(parse('ventas.user', true), 'ventas.user', 'user') && hit(parse('ventas user'), 'ventas.user'))
assert.deepEqual(match('CuentaContable', parse('x; conta')), [['Cuenta', false], ['Conta', true], ['ble', false]])
assert.deepEqual(match('Artículos', parse('icu')), [['Art', false], ['ícu', true], ['los', false]])
const big = [{ name: 'x', dbs: Array.from({ length: 100 }, (_, i) => ({ name: `d${i}`, tables: T(...Array.from({ length: 300 }, (_, j) => `tabla_${j}`)) })) }]
const t = performance.now(); search([], parse('tabla_29'), big, label, 300); const ms = performance.now() - t
assert(ms < 150, `${ms} ms`)
console.log(`buscador: bien, ${ms.toFixed(0)} ms con 30.000 tablas`)
