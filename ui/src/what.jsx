/* Qué se exporta: las bases de datos de la conexión y sus tablas, en un árbol con casillas */
import { useEffect, useRef, useState } from 'preact/hooks'
import { ChevronRight, Database, Eye, Table2 } from 'lucide-preact'
import { S, conn, label, loadObjects } from './store.js'
import { Filters, NO_FILTER, termsOf, useTables } from './finder.jsx'
import { hit, namesOf } from './find.js'
import { sizeOf } from './sidebar.jsx'
import { num, plural, size } from './values.js'

const SYSTEM = ['information_schema', 'mysql', 'performance_schema', 'sys']
export const key = (o) => `${o.schema}\0${o.name}`
/** Tablas y vistas de una base, o undefined si todavía no se han leído. */
export const objectsOf = (id, db) => S.open[id]?.objects[db] ?? S.open[id]?.index[db]
const basesOf = (id, first) => {
  if (conn(id).engine === 'sqlite') return ['main']
  const l = (S.open[id]?.dbs ?? []).filter((d) => d === first || !(conn(id).engine === 'mysql' && SYSTEM.includes(d.toLowerCase())))
  return first ? [first, ...l.filter((d) => d !== first)] : l
}

/** Lo marcado, por base: { db, all, list }. `sel` guarda en cada base `true` (entera) o las claves elegidas. */
export const chosen = (id, sel) => Object.entries(sel).map(([db, s]) => {
  const l = objectsOf(id, db)
  const list = s === true ? l ?? [] : (l ?? []).filter((o) => s.has(key(o)))
  return { db, all: s === true || (!!l && list.length === l.length), list }
}).filter((p) => p.all || p.list.length)

export function What({ id, db, sel, onChange, focus }) {
  const [filter, setFilter] = useState(NO_FILTER)
  const [open, setOpen] = useState({ [db || 'main']: true })
  const box = useRef()
  const lite = conn(id).engine === 'sqlite'
  const bases = basesOf(id, db)
  const by = termsOf(filter)
  const fit = bases.filter((d) => lite || hit(by.base, d))
  const left = useTables(by.table.length ? fit.map((d) => [id, d]) : [])
  const load = (d) => { if (!S.open[id]?.objects[d]) loadObjects(id, d) }
  useEffect(() => {
    // La tabla desde la que se abrió puede quedar lejos del principio
    const b = box.current, on = focus && b.querySelector('.wh:not(.top) input:checked')?.closest('.wh')
    if (on) b.scrollTop = on.offsetTop - b.offsetTop - b.clientHeight / 2
  }, [!!objectsOf(id, db)])

  const put = (d, v) => {
    const n = { ...sel }
    const l = objectsOf(id, d)
    if (v === true || (v.size && v.size === l?.length)) n[d] = true
    else if (v.size) n[d] = v
    else delete n[d]
    onChange(n)
  }
  /** Marca o quita estas tablas; sin lista, la base entera. */
  const mark = (d, on, some) => {
    if (!some) return put(d, on || new Set())
    const n = new Set(sel[d] === true ? objectsOf(id, d).map(key) : sel[d])
    for (const o of some) on ? n.add(key(o)) : n.delete(key(o))
    put(d, n)
  }

  const picks = chosen(id, sel)
  const bytes = picks.reduce((n, p) => n + (p.all ? sizeOf(id, p.db) : p.list.reduce((m, o) => m + (o.bytes ?? 0), 0)), 0)
  const count = picks.reduce((n, p) => n + p.list.length, 0)
  const rows = fit.map((d) => {
    const all = objectsOf(id, d)
    const own = !by.table.length
    const seen = own ? all : all?.filter((o) => hit(by.table, ...namesOf(o, label)))
    return { d, all, own, seen, open: !own || !!open[d] }
  }).filter((r) => r.own || r.seen?.length)

  // Lo marcado que el filtro no deja ver también se exporta
  const out = rows.reduce((n, r) => n - (r.seen ?? []).filter((o) => sel[r.d] === true || sel[r.d]?.has(key(o))).length, count)

  return (
    <div class="what">
      <Filters lite={lite} value={filter} onChange={setFilter} />
      <div class="wh-list" ref={box}>
        {rows.map(({ d, all, own, seen, open: on }) => {
          const p = picks.find((x) => x.db === d)
          const name = lite ? conn(id).name : d
          const full = own ? !!p?.all : seen.every((o) => sel[d] === true || sel[d]?.has(key(o)))
          return (
            <div key={d} class="wh-db">
              <div class="wh-top">
                <button type="button" class="wh-open" aria-expanded={on} aria-label={`Tablas de ${name}`} onClick={() => { setOpen({ ...open, [d]: !on }); if (!on) load(d) }}><ChevronRight size={14} class={`chev ${on ? 'open' : ''}`} /></button>
                <label class="wh top">
                  <input type="checkbox" checked={full} indeterminate={!full && !!p} onChange={(e) => { mark(d, e.currentTarget.checked, own ? null : seen); load(d) }} />
                  <Database size={15} strokeWidth={1.75} /><span class="t" title={name}>{name}</span>
                  {all && <small>{p && !p.all ? `${num(p.list.length)} de ${num(all.length)}` : num(all.length)}</small>}
                  <small class="kb">{size(sizeOf(id, d) || null)}</small>
                </label>
              </div>
              {on && (seen ? seen.map((o) => {
                const I = o.view ? Eye : Table2
                return (
                  <label key={key(o)} class={`wh ${o.view ? 'view' : ''}`}>
                    <input type="checkbox" checked={sel[d] === true || !!sel[d]?.has(key(o))} onChange={(e) => mark(d, e.currentTarget.checked, [o])} />
                    <I size={15} strokeWidth={1.75} /><span class="t" title={o.rows != null && !o.view ? `${label(o)}, unas ${plural(o.rows, 'fila', 'filas')}` : label(o)}>{label(o)}</span>
                    <small class="kb">{o.view ? 'vista' : size(o.bytes)}</small>
                  </label>)
              }) : <div class="skel d1"><i /><i /><i /></div>)}
              {on && seen && !seen.length && <p class="wh-none">Sin tablas</p>}
            </div>)
        })}
        {left > 0 ? <p class="wh-none" role="status">Leyendo las tablas de {plural(left, 'base de datos', 'bases de datos')}…</p> : !rows.length && <p class="wh-none">Nada se llama así.</p>}
      </div>
      <p class="wh-sum" role="status"><span>{!picks.length ? 'Nada marcado' : `${picks.length > 1 ? `${num(picks.length)} bases de datos` : ''}${picks.length > 1 && count ? ', ' : ''}${count || picks.length === 1 ? plural(count, 'objeto', 'objetos') : ''}`}{out > 0 && <em>, {plural(out, 'oculto', 'ocultos')} por el filtro</em>}</span>{bytes > 0 && <b>{size(bytes)}</b>}</p>
    </div>
  )
}
