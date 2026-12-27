import { useEffect, useRef, useState } from 'preact/hooks'
import { listen } from '@tauri-apps/api/event'
import { Search, Square, Table2 } from 'lucide-preact'
import { call, conn, label, openTable, openTab, uid } from './store.js'
import { Btn, Help } from './ui.jsx'
import { plural, textOf } from './values.js'

export const huntIn = (id, db) => openTab({ kind: 'hunt', conn: id, db })

/** Busca un texto en todas las tablas; lo encontrado va apareciendo según se leen. */
export function HuntTab({ tab, on }) {
  const { conn: id, db } = tab
  const [q, setQ] = useState('')
  const [run, setRun] = useState(null) // { q, hits, done, total, name, end, error }
  const job = useRef(null)
  const input = useRef()
  useEffect(() => { if (on && !run) input.current.focus() }, [on])
  useEffect(() => {
    const off = listen('hunt', ({ payload: p }) => p.job === job.current && setRun((r) => ({ ...r, done: p.done, total: p.total, name: p.name, hits: p.hit ? [...r.hits, p.hit] : r.hits })))
    return () => { off.then((f) => f()); stop() }
  }, [])
  const stop = () => { if (job.current) call('cancel', { id, tab: job.current }).catch(() => {}) }
  const go = async (e) => {
    e?.preventDefault()
    const text = q.trim()
    if (!text) return
    stop()
    const mine = (job.current = `hunt:${uid()}`)
    setRun({ q: text, hits: [], done: 0, total: 0 })
    let end, error
    try { end = await call('hunt', { id, job: mine, db, text }) } catch (x) { error = String(x) }
    if (job.current !== mine) return
    job.current = null
    setRun((r) => ({ ...r, end: end ?? { tables: r.done, stopped: true, skipped: [] }, error }))
  }
  const open = (h, row) => openTable(id, db, { schema: h.schema, name: h.name, view: false }, row?.key.length ? { conds: row.key.map(([col, value]) => ({ col, op: 'eq', value: textOf(value) })) } : { search: run.q })
  const busy = run && !run.end
  const rows = run?.hits.reduce((n, h) => n + h.rows.length, 0)
  const more = run?.hits.some((h) => h.more)
  const base = conn(id).engine === 'sqlite' ? conn(id).name : db
  return (
    <div class="tabbody"><div class="pane dbview hunt">
      <header><div><h1>Buscar en {base}<Help id="hunt" /></h1><p class="dim">Busca un texto en todas las tablas a la vez.</p></div></header>
      <form class="tools" onSubmit={go}>
        <div class="search"><Search size={15} strokeWidth={1.75} /><input ref={input} type="search" value={q} placeholder="Un nombre, un correo, un número…" aria-label="Texto que buscar" spellcheck={false} onInput={(e) => setQ(e.currentTarget.value)} /></div>
        {busy ? <Btn icon={Square} onClick={stop}>Detener</Btn> : <Btn kind="pri" type="submit" disabled={!q.trim()}>Buscar</Btn>}
      </form>
      {busy && <div class="hbar"><div class="tf-bar" role="progressbar" aria-valuemin={0} aria-valuemax={run.total} aria-valuenow={run.done}><i style={{ transform: `scaleX(${run.total ? run.done / run.total : 0})` }} /></div><p class="dim">{run.name ? `Mirando ${run.name}, ${run.done + 1} de ${run.total}` : 'Preparando…'}</p></div>}
      {run?.error && <p class="note err" role="alert">{run.error}</p>}
      {run && (run.end || rows > 0) && !run.error && <p class="hsum" role="status">{rows ? `${more ? 'Más de ' : ''}${plural(rows, 'fila encontrada', 'filas encontradas')} en ${plural(run.hits.length, 'tabla', 'tablas')}` : run.end.stopped ? 'Nada hasta ahora' : `«${run.q}» no está en ninguna tabla`}{run.end?.stopped ? '. Búsqueda detenida.' : run.end && !rows ? '. No se miran los campos binarios.' : '.'}</p>}
      {run?.hits.map((h) => (
        <section key={`${h.schema}.${h.name}`}>
          <h2><Table2 size={15} strokeWidth={1.75} /><button type="button" class="link" onClick={() => open(h)}>{label(h)}</button><small>{h.more ? `más de ${h.rows.length}` : plural(h.rows.length, 'fila', 'filas')}</small></h2>
          {h.rows.map((r, i) => (
            <button type="button" class="hit" key={i} onClick={() => open(h, r)}>{r.key.filter(([c]) => !r.found.some((f) => f.col === c)).map(([c, x]) => <span class="dim" key={c}><small>{c}</small> {textOf(x).slice(0, 40)}</span>)}{r.found.slice(0, 4).map((f) => <span key={f.col}><small>{f.col}</small> {f.before}<mark>{f.hit}</mark>{f.after}</span>)}</button>
          ))}
          {h.more && <Btn kind="ghost" onClick={() => open(h)}>Ver todas en la tabla</Btn>}
        </section>
      ))}
      {run?.end?.skipped.length > 0 && <details><summary>{plural(run.end.skipped.length, 'tabla no se pudo leer', 'tablas no se pudieron leer')}</summary><ul>{run.end.skipped.map(([n, m]) => <li key={n}><b>{n}</b>: {m}</li>)}</ul></details>}
    </div></div>
  )
}
