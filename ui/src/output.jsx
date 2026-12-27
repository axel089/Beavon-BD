/* Salida: cada sentencia que ejecuta la aplicación, en vivo */
import './output.css'
import { memo } from 'preact/compat'
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks'
import { ArrowDown, ChevronDown, ChevronRight, ChevronUp, Copy, Eraser, Search, SquareTerminal } from 'lucide-preact'
import { listen } from '@tauri-apps/api/event'
import { MySQL, PostgreSQL, SQLite } from '@codemirror/lang-sql'
import { highlightCode, tagHighlighter, tags as t } from '@lezer/highlight'
import { S, conn, newSql, persist, toast, useStore } from './store.js'
import { Btn, Help, IconBtn, Resizer, Switch, useKey } from './ui.jsx'
import { num, plural } from './values.js'

const LIMIT = 500
const HEIGHT = 230
const read = (k, d) => { try { return JSON.parse(localStorage.getItem(k)) ?? d } catch { return d } }

// Las internas se guardan aparte para que no desplacen a las del usuario
let mine = [], inner = []
const subs = new Set()
const tell = () => subs.forEach((f) => f())
const add = (list, e) => {
  const i = list.findLastIndex((x) => x.id === e.id)
  if (i >= 0) return list.with(i, e)
  return [...list, e].slice(-LIMIT)
}
listen('sql', ({ payload }) => {
  for (const e of payload) if (!conn(e.conn) || S.open[e.conn] || S.busy[e.conn]) e.internal ? (inner = add(inner, e)) : (mine = add(mine, e))
  tell()
})

const colors = tagHighlighter([
  { tag: [t.keyword, t.operatorKeyword, t.modifier], class: 'k' },
  { tag: [t.string, t.special(t.string)], class: 's' },
  { tag: [t.number, t.bool, t.null], class: 'n' },
  { tag: [t.lineComment, t.blockComment], class: 'c' },
  { tag: [t.typeName, t.standard(t.name)], class: 't' },
])
const dialects = { mysql: MySQL, postgres: PostgreSQL, sqlite: SQLite }

function Code({ sql, engine }) {
  return useMemo(() => {
    const out = []
    const lang = (dialects[engine] ?? SQLite).language
    highlightCode(sql, lang.parser.parse(sql), colors, (s, c) => out.push(c ? <i class={c}>{s}</i> : s), () => out.push('\n'))
    return out
  }, [sql, engine])
}

const time = (us) => (us == null ? '' : us < 1000 ? '< 1 ms' : us < 1e6 ? `${num(Math.round(us / 1000))} ms` : `${(us / 1e6).toLocaleString('es', { maximumFractionDigits: 2 })} s`)
const clock = (at) => new Date(at).toLocaleTimeString('es', { hour12: false })
const oneLine = (s) => s.replace(/\s+/g, ' ').trim()
const rows = (e) => (e.error ? 'Error' : e.us == null ? '' : e.read ? plural(e.rows, 'fila', 'filas') : /^\W*(insert|update|delete|replace|merge|copy|load)\b/i.test(e.sql) ? plural(e.rows, 'afectada', 'afectadas') : '')
const place = (e) => { const c = conn(e.conn); return !c ? e.db : c.engine === 'sqlite' || !e.db ? c.name : `${c.name}, ${e.db}` }

const Row = memo(function Row({ e, open, toggle, where, engine, live }) {
  const short = useMemo(() => oneLine(e.sql).slice(0, 400), [e.sql])
  const long = e.sql.length > 90 || e.sql.includes('\n')
  return (
    <li class={`q ${e.error ? 'bad' : ''} ${e.internal ? 'inner' : ''}`}>
      <div>
        <time>{clock(e.at)}</time>
        <span class="where" title={where}>{where}</span>
        <button type="button" class="sql1" aria-expanded={open} onClick={() => toggle(e.id)}><ChevronRight size={13} class={`chev ${open ? 'open' : ''} ${long || e.error ? '' : 'off'}`} /><code><Code sql={short} engine={engine} /></code></button>
        {e.n > 1 && <span class="tag" title="Sentencias parecidas y seguidas, agrupadas">{plural(e.n, 'sentencia', 'sentencias')}</span>}
        <span class="ops">
          <IconBtn icon={Copy} size={14} label="Copiar SQL" onClick={() => navigator.clipboard.writeText(e.sql).then(() => toast('SQL copiado.'))} />
          <IconBtn icon={SquareTerminal} size={14} label={!live ? 'La conexión está cerrada' : e.cut ? 'El SQL está recortado y no se puede abrir' : 'Abrir en una consulta nueva'} disabled={!live || e.cut} onClick={() => newSql(e.conn, e.db, e.sql)} />
        </span>
        <span class="res">{rows(e)}</span>
        <span class="ms">{e.us == null ? <span class="spin" role="img" aria-label="Ejecutándose" /> : time(e.us)}</span>
      </div>
      {e.error && <p>{e.error}</p>}
      {open && <pre class="code"><Code sql={e.sql} engine={engine} />{e.cut && <i class="c">{'\n…'}</i>}</pre>}
    </li>
  )
})

/** Panel inferior con las consultas ejecutadas. */
export function OutputPanel() {
  useStore()
  const [, tick] = useState(0)
  const [open, setOpen] = useState(() => read('output', false))
  const [height, setHeight] = useState(() => read('outputHeight', HEIGHT))
  const [all, setAll] = useState(() => read('outputInternal', false))
  const [q, setQ] = useState('')
  const [wide, setWide] = useState(() => new Set())
  const [stuck, setStuck] = useState(true) // sigue la última entrada
  const list = useRef()
  useEffect(() => { const f = () => tick((n) => n + 1); subs.add(f); f(); return () => subs.delete(f) }, [])
  const show = (v) => { setOpen(v); persist('output', v); if (v) setStuck(true) }
  useKey((e) => {
    if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== 'j' || S.dialog) return
    e.preventDefault()
    show(!open)
  }, [open])

  const toggle = useRef((id) => { setStuck(false); setWide((w) => { const n = new Set(w); n.delete(id) || n.add(id); return n }) }).current
  const last = mine.at(-1)
  const seen = useMemo(() => {
    if (!open) return []
    const l = all ? [...mine, ...inner].sort((a, b) => a.id - b.id) : mine
    const s = q.trim().toLowerCase()
    return s ? l.filter((e) => `${e.sql} ${e.error ?? ''} ${place(e)}`.toLowerCase().includes(s)) : l
  }, [open, all, q, mine, inner, S.conns])
  useLayoutEffect(() => { if (open && stuck) list.current.scrollTop = list.current.scrollHeight }, [open, stuck, seen, height])

  if (!open) return (
    <button type="button" class={`outbar ${last?.error ? 'bad' : ''}`} onClick={() => show(true)} aria-expanded="false" title="Mostrar la salida (Ctrl + J)">
      <ChevronUp size={15} /><b>Salida</b>
      {last ? <><code>{oneLine(last.sql).slice(0, 300)}</code>{last.error && <span class="err">Error</span>}<span class="ms">{last.us == null ? <span class="spin" /> : time(last.us)}</span></> : <span class="dim">Las consultas que se ejecuten aparecerán aquí</span>}
    </button>
  )
  return (
    <>
      <Resizer axis="y" sign={-1} value={height} min={120} max={() => Math.max(120, innerHeight - 260)} label="Altura de la salida" onReset={() => { setHeight(HEIGHT); persist('outputHeight', HEIGHT) }} onChange={(v) => { setHeight(v); persist('outputHeight', v) }} />
      <section class="output" aria-label="Salida" style={{ height: `${height}px` }}>
        <header>
          <b>Salida</b><Help id="output" /><span class="dim count">{plural(seen.length, 'consulta', 'consultas')}</span>
          <span class="grow" />
          <label class="search"><Search size={14} strokeWidth={1.75} /><input type="search" placeholder="Buscar" aria-label="Buscar en la salida" value={q} onInput={(e) => setQ(e.currentTarget.value)} /></label>
          <span class="inner-sw"><span>Mostrar internas</span><Switch checked={all} label="Mostrar internas" title="Consultas del catálogo y ajustes que hace la aplicación" onChange={(v) => { setAll(v); persist('outputInternal', v) }} /></span>
          <IconBtn icon={Eraser} label="Limpiar la salida" disabled={!mine.length && !inner.length} onClick={() => { mine = []; inner = []; setWide(new Set()); setStuck(true); tell() }} />
          <IconBtn icon={ChevronDown} label="Ocultar la salida (Ctrl + J)" onClick={() => show(false)} />
        </header>
        <ol ref={list} tabIndex={-1} onScroll={(e) => { const x = e.currentTarget; setStuck(x.scrollHeight - x.scrollTop - x.clientHeight < 24) }}>
          {seen.map((e) => <Row key={e.id} e={e} open={wide.has(e.id)} toggle={toggle} where={place(e)} engine={conn(e.conn)?.engine} live={!!S.open[e.conn]} />)}
          {!seen.length && <li class="none">{q ? `Nada coincide con «${q}».` : 'Ordena una tabla, filtra o ejecuta una consulta y verás aquí su SQL y su tiempo.'}</li>}
        </ol>
        {!stuck && <span class="tolast"><Btn icon={ArrowDown} onClick={() => setStuck(true)}>Ir a la última</Btn></span>}
      </section>
    </>
  )
}
