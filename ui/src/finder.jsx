import './finder.css'
import { useEffect } from 'preact/hooks'
import { Database, DatabaseZap, Eye, Table2, WholeWord, X } from 'lucide-preact'
import { S, conn, connect, expand, keepTab, kindOf, label, openTab, openTable, weigh } from './store.js'
import { Badge, Objects, Row, connMenu, dbMenu, sizeOf, tableMenu } from './sidebar.jsx'
import { reach } from './projects.jsx'
import { IconBtn } from './ui.jsx'
import { plural } from './values.js'
import { match, parse, search } from './find.js'

const MAX = 300

const NONE = { q: '', exact: false }
export const NO_FILTER = { base: NONE, table: NONE }
export const termsOf = (f) => ({ base: parse(f.base.q, f.base.exact), table: parse(f.table.q, f.table.exact) })

const Filter = ({ icon: I, value, text, label, onChange, onLeave }) => (
  <div class="find side-find" title={'Separa varios nombres con ;'}><I size={15} strokeWidth={1.75} />
    <input type="text" value={value.q} placeholder={text} aria-label={label} spellcheck={false} onInput={(e) => { const q = e.currentTarget.value; onChange(q ? { ...value, q } : NONE) }}
      onKeyDown={(e) => {
        if (e.key === 'Escape' && value.q) { onChange(NONE); e.stopPropagation() }
        else if ((e.key === 'ArrowDown' || e.key === 'Enter') && onLeave) onLeave()
        else if (e.key !== 'Enter') return
        e.preventDefault()
      }} />
    {value.q && <><IconBtn icon={WholeWord} size={15} label="Solo el nombre exacto" aria-pressed={value.exact} onClick={() => onChange({ ...value, exact: !value.exact })} />
      <IconBtn icon={X} size={14} label="Quitar filtro" onClick={(e) => { e.currentTarget.closest('.find').querySelector('input').focus(); onChange(NONE) }} /></>}
  </div>
)
/** Dos filtros que se combinan: bases de datos y tablas. */
export const Filters = ({ value, onChange, lite, onLeave }) => (
  <div class="finds">
    {!lite && <Filter icon={Database} value={value.base} text="Filtrar BD" label="Filtrar bases de datos" onChange={(base) => onChange({ ...value, base })} onLeave={onLeave} />}
    <Filter icon={Table2} value={value.table} text="Filtrar tablas" label="Filtrar tablas" onChange={(table) => onChange({ ...value, table })} onLeave={onLeave} />
  </div>
)

const Mark = ({ text, by }) => { const l = match(text, by); return l.length ? l.map(([s, hit], i) => (hit ? <mark key={i}>{s}</mark> : s)) : text }

/** Dónde se busca: todas las conexiones, o las bases de datos del proyecto abierto. */
function places() {
  const all = (c) => (c.engine === 'sqlite' ? ['main'] : S.open[c.id]?.dbs ?? [])
  if (!S.project) return S.conns.map((c) => ({ c, dbs: all(c) }))
  const by = new Map()
  for (const i of S.project.databases) if (conn(i.conn)) by.set(i.conn, [...(by.get(i.conn) ?? []), i.engine === 'sqlite' ? 'main' : i.db])
  return [...by].map(([id, dbs]) => ({ c: conn(id), dbs }))
}

const reading = new Set() // `conexión|base`
let queue = [], workers = 0
async function read() {
  if (workers >= 3) return
  workers++
  for (let k; (k = queue.shift());) {
    const [id, d] = k.split(/\|(.*)/s)
    reading.add(k)
    if (S.open[id]) await weigh(id, d).catch(() => {})
    reading.delete(k)
  }
  workers--
}
/** Lee las tablas que falten de estas bases de datos ([conexión, base]) y dice cuántas quedan. */
export function useTables(spots) {
  const left = spots.filter(([id, d]) => S.open[id] && !S.open[id].objects[d] && !S.open[id].index[d])
  // PostgreSQL solo enseña las tablas de una base conectándose a ella: de tres en tres, y antes las de este filtro
  useEffect(() => {
    const want = left.filter(([id]) => conn(id).engine === 'postgres').map((x) => x.join('|')).filter((k) => !reading.has(k))
    queue = [...want, ...queue.filter((k) => !want.includes(k))]
    for (let i = 0; i < 3; i++) read()
  }, [left.map((x) => x.join('|')).join()])
  return left.length
}

export function FindTree({ filter }) {
  const by = termsOf(filter)
  const spots = places()
  const scope = spots.map(({ c, dbs }) => ({ c, name: c.name, dbs: dbs.map((db) => ({ db, name: db === 'main' && c.engine === 'sqlite' ? '' : db, tables: (S.open[c.id]?.objects[db] ?? S.open[c.id]?.index[db] ?? []) })) }))
  // Solo se leen las bases de datos que pasan su filtro
  const left = useTables(by.table.length ? search(by.base, [], scope, label).list.flatMap(({ c, dbs }) => dbs.map(({ db }) => [c.id, db])).filter(([id, d]) => d === 'main' || S.open[id]?.dbs.includes(d)) : [])
  const cur = S.tabs.find((t) => t.id === S.active)
  const found = search(by.base, by.table, scope, label, MAX)
  // Sin filtro de tablas, de un archivo SQLite o de un proyecto ya se conoce todo
  const off = spots.filter(({ c }) => !S.open[c.id] && (by.table.length || (c.engine !== 'sqlite' && !S.project))).length
  return (
    <>
      {found.list.map(({ c, dbs }) => { const o = S.open[c.id], lite = c.engine === 'sqlite'; return (
        <div key={c.id}>
          <Row depth={0} icon={<Badge engine={kindOf(c)} />} text={c.name} shown={<Mark text={c.name} by={by.base} />} online={!!o} bytes={sizeOf(c.id) || null} busy={S.busy[c.id]} onClick={() => (!o ? S.busy[c.id] || connect(c.id) : lite && openTab({ kind: 'db', conn: c.id, db: 'main' }))} menu={() => connMenu(c)} />
          {dbs.map(({ db, tables }) => (
            <div key={db}>
              {!lite && <Row depth={1} icon={<Database size={15} strokeWidth={1.75} />} text={db} shown={<Mark text={db} by={by.base} />} bytes={sizeOf(c.id, db) || null} open={by.table.length ? undefined : !!o?.expanded[db]} onToggle={() => (o?.expanded[db] ? expand(c.id, db, false) : reach({ conn: c.id, engine: c.engine, db }, false))} active={cur?.kind === 'db' && cur.conn === c.id && cur.db === db} onClick={() => reach({ conn: c.id, engine: c.engine, db })} menu={() => (o ? dbMenu(c.id, db) : [{ icon: DatabaseZap, text: 'Conectar y abrir', run: () => reach({ conn: c.id, engine: c.engine, db }) }])} />}
              {!by.table.length && o && (lite ? <Objects id={c.id} db={db} depth={1} /> : o.expanded[db] && <Objects id={c.id} db={db} depth={2} />)}
              {tables.map((t) => <Row key={`${t.schema}.${t.name}`} depth={lite ? 1 : 3} icon={t.view ? <Eye size={15} strokeWidth={1.75} /> : <Table2 size={15} strokeWidth={1.75} />} text={label(t)} tip={lite ? label(t) : `${label(t)} en ${db}, ${c.name}`} shown={<Mark text={label(t)} by={by.table} />} bytes={t.bytes}
                active={cur?.kind === 'table' && cur.conn === c.id && cur.db === db && cur.schema === t.schema && cur.name === t.name} onClick={() => openTable(c.id, db, t)} onDblClick={() => keepTab()} menu={() => tableMenu(c.id, db, t)} />)}
            </div>
          ))}
        </div>
      ) })}
      <p class="hint d0" role="status">{[
        left > 0 ? `Leyendo las tablas de ${plural(left, 'base de datos', 'bases de datos')}…` : !found.list.length && 'No hay nada con ese nombre.',
        found.more > 0 && `Hay ${plural(found.more, 'tabla más', 'tablas más')}. ${by.base.length ? 'Escribe más del nombre para acotar.' : 'Filtra también por BD para acotar.'}`,
        off > 0 && `${off === 1 ? 'Hay una conexión cerrada: conéctala para buscar también en ella.' : `Hay ${off} conexiones cerradas: conéctalas para buscar también en ellas.`}`,
      ].filter(Boolean).join(' ')}</p>
    </>
  )
}
