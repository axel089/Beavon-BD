import './explain.css'
import { useEffect, useRef, useState } from 'preact/hooks'
import { CircleCheck, Copy, Info, Plus, Square, SquareArrowOutUpRight, Timer, TriangleAlert, X, Zap } from 'lucide-preact'
import { call, change, conn, locked, newSql, toast } from './store.js'
import { Btn, Help, IconBtn, Segmented } from './ui.jsx'
import { num } from './values.js'

const ICON = { index: Zap, warn: TriangleAlert, info: Info, ok: CircleCheck }
const round = (n) => (n == null ? '' : num(n < 10 ? Math.round(n * 100) / 100 : Math.round(n)))
const time = (n) => (n == null ? '' : `${round(n)} ms`)

/** El árbol en filas, con su profundidad. */
const flat = (n, depth = 0, out = []) => { out.push([n, depth]); n.children.forEach((k) => flat(k, depth + 1, out)); return out }

function Steps({ d }) {
  const rows = flat(d.root)
  const costs = rows.some(([n]) => n.cost != null)
  const share = rows.some(([n]) => n.share != null)
  const counts = rows.some(([n]) => n.rows != null || n.actual != null)
  return (
    <table class="plain steps">
      <thead><tr><th>Paso</th>{counts && <th class="num">Filas estimadas</th>}{counts && d.measured && <th class="num">Filas reales</th>}{d.measured && counts ? <th class="num">Tiempo</th> : costs && <th class="num">Costo</th>}{share && <th>Peso</th>}</tr></thead>
      <tbody>{rows.map(([n, depth], i) => (
        <tr key={i} class={n.hot ? 'hot' : ''}>
          <td><div class="step" style={{ '--d': depth }}>
            <p><b>{n.title}</b>{n.table && <code>{n.table}</code>}{n.hot && <span class="tag">{share ? 'El paso más caro' : 'La lectura más grande'}</span>}</p>
            {n.info.map((t, k) => <small key={k}>{t}</small>)}
          </div></td>
          {counts && <td class="num">{round(n.rows)}</td>}{counts && d.measured && <td class="num">{round(n.actual)}</td>}
          {d.measured && counts ? <td class="num">{time(n.ms)}</td> : costs && <td class="num">{round(n.cost)}</td>}
          {share && <td class="share">{n.share != null && <><i><u style={{ width: `${n.share * 100}%` }} /></i><span>{Math.round(n.share * 100)} %</span></>}</td>}
        </tr>
      ))}</tbody>
    </table>
  )
}

/** Plan de la sentencia con sus consejos. Solo lee: medir es un botón aparte y el índice pasa por la revisión de SQL. */
export function Plan({ tab, sql, cursor, onClose }) {
  const { conn: id, db } = tab
  const [d, setD] = useState(null)
  const [error, setError] = useState(null)
  const [busy, setBusy] = useState(true)
  const [view, setView] = useState('steps')
  const turn = useRef(0)
  const load = async (measure) => {
    const n = ++turn.current
    setBusy(true)
    setError(null)
    try {
      const r = await call('explain', { id, tab: tab.id, db: db ?? '', sql: d?.sql ?? sql, cursor: d ? null : cursor, measure })
      if (n === turn.current) setD(r)
    } catch (e) { if (n === turn.current) setError(String(e)) }
    if (n === turn.current) setBusy(false)
  }
  const stop = () => call('cancel', { id, tab: `${tab.id}:explain` }).catch((e) => toast(e, 'error'))
  useEffect(() => { load(false); return () => { turn.current = -1; call('cancel', { id, tab: `${tab.id}:explain` }).catch(() => {}) } }, [])
  const copy = (t) => navigator.clipboard.writeText(t).then(() => toast('SQL copiado.'))
  const create = async (x) => { if (await change(id, x.table.db || db, { op: 'add_index', ...x, unique: false }, { title: 'Crear índice', action: 'Crear índice' })) load(d.measured) }
  return (
    <section class="plan" aria-label="Análisis de la consulta" aria-busy={busy}>
      <header>
        <b>{d?.measured ? 'Plan medido' : 'Plan estimado'}</b><Help id="plan" />
        {d && <span class="dim">{d.measured ? `La consulta tardó ${time(d.ms)}` : 'La consulta no se ha ejecutado'}</span>}
        <span class="grow" />
        {busy ? <><span class="spin" /><Btn icon={Square} onClick={stop}>Detener</Btn></> : d && <Btn icon={Timer} disabled={!!d.no_measure} title={d.no_measure ?? 'Ejecuta la consulta en modo de solo lectura para medir tiempos y filas reales'} onClick={() => load(true)}>{d.measured ? 'Medir otra vez' : 'Medir de verdad'}</Btn>}
        <IconBtn icon={X} label="Cerrar el análisis" onClick={onClose} />
      </header>
      <div class="plan-body">
        {error && <><p class="note err" role="alert">{error}</p>{!d && <pre class="code">{sql}</pre>}</>}
        {d && <>
          <pre class="plan-sql" title={d.sql}>{d.sql.replace(/\s+/g, ' ')}</pre>
          {d.no_measure && <p class="dim">{d.no_measure} Por eso solo se enseña el plan estimado.</p>}
          <ul class="tips-list">{d.advice.map((a, i) => { const I = ICON[a.kind]; const no = locked(id); return (
            <li key={i} class={a.kind}><I size={18} strokeWidth={1.75} /><div>
              <b>{a.title}</b><p>{a.text}</p><p class="dim">{a.why}</p>
              {a.sql && <div class="plan-do"><pre class="code">{a.sql}</pre><IconBtn icon={Copy} label="Copiar" onClick={() => copy(a.sql)} />
                {a.index ? !conn(id).isar && <Btn icon={Plus} disabled={!!no || busy} title={no} onClick={() => create(a.index)}>Crear índice…</Btn> : <Btn icon={SquareArrowOutUpRight} onClick={() => newSql(id, db, a.sql, 'Estadísticas')}>Abrir en una pestaña</Btn>}</div>}
            </div></li>
          ) })}</ul>
          <div class="plan-view"><Segmented label="Vista del plan" value={view} onChange={setView} items={[['steps', 'Pasos'], ['raw', 'Original']]} />{d.note && <span class="dim">{d.note}</span>}</div>
          {view === 'steps' ? <Steps d={d} /> : <pre class="code raw">{d.raw}</pre>}
        </>}
      </div>
    </section>
  )
}
