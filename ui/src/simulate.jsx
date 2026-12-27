import './simulate.css'
import { useEffect, useRef, useState } from 'preact/hooks'
import { Check as Tick, ChevronRight, CircleCheck, FlaskConical, Play, RotateCcw, Square, StepForward, Trash2 } from 'lucide-preact'
import { listen } from '@tauri-apps/api/event'
import { S, ask, call, conn, current, label, openTab, persist, saveDrafts, set, toast, uid } from './store.js'
import { moved, usePack } from './windows.js'
import { Detail, KIND, Side, stamp } from './compare.jsx'
import { Btn, Check, Field, Help, Modal, Resizer, Segmented, Select } from './ui.jsx'
import { Editor } from './editor.jsx'
import { Assist, Fix } from './ai.jsx'
import { Grid } from './grid.jsx'
import { num, plural, size } from './values.js'

/** Abre una simulación de la base con el SQL ya escrito. El nombre único permite tener varias a la vez. */
export const simulateWith = (id, db, sql = '') => openTab({ kind: 'simulate', conn: id, db, sql, name: uid() })

/** Elige la base y abre la simulación. Propone la de la pestaña actual. */
export function SimulateDialog({ value, done }) {
  const t = current()
  const [v, setV] = useState(value ?? (S.open[t?.conn] && t.db && !conn(t.conn).isar ? { id: t.conn, db: t.db } : { id: '', db: '' }))
  const shown = useRef(true)
  useEffect(() => () => { shown.current = false }, [])
  // Solo cabe un diálogo: si conectar pidió la contraseña, este se cerró y hay que volver a él
  const pick = (n) => (shown.current ? setV(n) : ask('simulate', { value: n }))
  const go = () => { if (v.id && v.db) { done(); simulateWith(v.id, v.db) } }
  return (
    <Modal help="simulate" title="Nueva simulación" onClose={() => done()} onSubmit={go} foot={<><Btn onClick={() => done()}>Cancelar</Btn><Btn kind="pri" type="submit" disabled={!v.id || !v.db}>Continuar</Btn></>}>
      <p>Prueba cambios en una copia temporal. La base de datos real no cambia hasta que tú lo apliques.</p>
      <Side title="Base de datos" hint="la que se copia" value={v} onChange={pick} writable />
    </Modal>
  )
}

const nameOf = (tab) => (conn(tab.conn)?.engine === 'sqlite' ? conn(tab.conn).name : tab.db)
const key = (t) => `${t.schema}|${t.name}`
/** Hasta aquí se copia todo sin preguntar. */
const SMALL = 200 * 1024 * 1024
const ROWS = [100, 1000, 10000]

export function SimulateTab({ tab, on }) {
  const was = tab.was?.sim // llega de otra ventana, con su copia
  const [sim, setSim] = useState(was?.sim ?? null)
  const [step, setStep] = useState(null) // texto de lo que está haciendo
  const first = useRef(tab.cold || was ? null : tab.sql) // la que vuelve de otra sesión no se ejecuta sola
  useEffect(() => {
    const u = listen('sim', (e) => e.payload[0] === tab.id && setStep((s) => (s === null ? s : `${e.payload[1]}…`)))
    return () => { u.then((f) => f()); if (!moved.has(tab.id)) call('sim_end', { tab: tab.id }).catch((e) => toast(e, 'error')) }
  }, [])
  usePack(tab, 'sim', () => step === null && { sim })
  const stop = () => call('sim_stop', { tab: tab.id }).catch(() => {})
  const p = { tab, on, step, setStep, stop }
  return <div class="tabbody">{sim ? <Live key={sim.copy} {...p} sim={sim} first={first} leave={() => { setStep(null); setSim(null) }} /> : <Setup {...p} auto={!!first.current?.trim()} done={setSim} />}</div>
}

const Busy = ({ step, stop }) => <div class="status sync"><span class="spin" /><span role="status">{step}</span><span class="grow" /><Btn icon={Square} onClick={stop}>Detener</Btn></div>

function Setup({ tab, step, setStep, stop, auto, done }) {
  const c = conn(tab.conn), lite = c.engine === 'sqlite'
  const [tables, setTables] = useState(null)
  const [scope, setScope] = useState('all')
  const [picked, setPicked] = useState(new Set())
  const [rows, setRows] = useState(1000)
  const twins = S.conns.filter((x) => x.engine === c.engine && S.open[x.id] && !x.read_only)
  const [to, setTo] = useState(c.read_only ? '' : c.id)
  const [error, setError] = useState(null)
  const total = tables?.reduce((n, t) => n + (t.bytes ?? 0), 0) ?? 0

  const start = async (how = scope) => {
    setError(null); setStep('Preparando la copia…')
    try {
      done(await call('sim_start', { id: tab.conn, tab: tab.id, db: tab.db, to: lite || to === c.id ? null : to, only: how === 'some' ? tables.filter((t) => picked.has(key(t))).map((t) => [t.schema, t.name]) : null, sample: how === 'sample' ? rows : null }))
    } catch (e) { setError(String(e)) }
    setStep(null)
  }
  useEffect(() => {
    call('sim_plan', { id: tab.conn, tab: tab.id, db: tab.db, sql: tab.sql ?? '' }).then((l) => {
      setTables(l)
      const hit = l.filter((t) => t.involved)
      setPicked(new Set(hit.map(key)))
      const big = l.reduce((n, t) => n + (t.bytes ?? 0), 0) > SMALL
      if (big && hit.length) setScope('some')
      if (auto && !big && (lite || !c.read_only)) start('all')
    }, (e) => setError(String(e)))
  }, [])
  const flip = (t) => { const n = new Set(picked); n.has(key(t)) ? n.delete(key(t)) : n.add(key(t)); setPicked(n) }
  const chosen = tables?.filter((t) => picked.has(key(t))) ?? []

  return (
    <><div class="pane"><div class="simnew">
      <header><h1>Simular cambios en {nameOf(tab)}<Help id="simulate" /></h1><p class="dim">Se hace una copia temporal, ejecutas ahí lo que quieras y ves cómo quedaría. La base de datos real no cambia hasta que tú lo apliques.</p></header>
      {error && <p class="note err pre" role="alert">{error}</p>}
      {!lite && <div class="pick">
        <Segmented label="Qué copiar" value={scope} onChange={setScope} items={[['all', 'Toda la BD'], ['some', 'Algunas tablas'], ['sample', 'Una muestra']]} />
        {scope === 'all' && <p class="dim">{tables ? `${plural(tables.length, 'tabla', 'tablas')}, ${size(total)}.` : 'Calculando el tamaño…'}{total > SMALL ? ' Es una base de datos grande y copiarla puede tardar y ocupar espacio en el servidor.' : ''}</p>}
        {scope === 'some' && <><p class="dim">La copia será parcial: solo podrás usar estas tablas.{chosen.length ? ` ${plural(chosen.length, 'marcada', 'marcadas')}, ${size(chosen.reduce((n, t) => n + (t.bytes ?? 0), 0))}.` : ''}</p>
          <div class="list">{tables?.map((t) => <div key={key(t)}><Check checked={picked.has(key(t))} disabled={!!step} onChange={() => flip(t)}>{label(t)}</Check><span class="dim">{t.rows == null || t.rows < 0 ? '' : `${plural(t.rows, 'fila', 'filas')} aprox., `}{size(t.bytes)}</span></div>)}</div></>}
        {scope === 'sample' && <><div class="where"><span>Como mucho</span><Select label="Filas por tabla" value={rows} onChange={(v) => setRows(Number(v))} items={ROWS.map((n) => [n, `${num(n)} filas`])} /><span>de cada tabla</span></div><p class="note">Sirve para probar, pero no se podrá aplicar: con parte de las filas no se sabe qué pasaría con el resto.</p></>}
      </div>}
      {!lite && (twins.length > 1 || c.read_only) && <div class="where"><span>Hacer la copia en</span><Select label="Conexión donde se hace la copia" value={to} placeholder="Elige una conexión" onChange={setTo} items={twins.map((x) => [x.id, x.id === c.id ? `${x.name} (la misma)` : x.name])} />{c.read_only && <span class="dim">{c.name} es de solo lectura.</span>}</div>}
      <div class="go"><Btn icon={FlaskConical} kind="pri" disabled={!!step || !tables || (!lite && !to) || (scope === 'some' && !chosen.length)} onClick={() => start()}>Crear la copia</Btn></div>
    </div></div>
    {step && <Busy step={step} stop={stop} />}</>
  )
}

function Live({ tab, on, sim, step, setStep, stop, first, leave }) {
  const c = conn(tab.conn), base = nameOf(tab)
  const api = useRef()
  const was = tab.was?.sim?.sim?.copy === sim.copy ? tab.was.live : null
  const [ran, setRan] = useState(was?.ran ?? []) // todo lo ejecutado en esta copia
  const [diff, setDiff] = useState(was?.diff ?? null)
  const [error, setError] = useState(was?.error ?? null)
  const [view, setView] = useState(was?.view ?? 'changes')
  const [notes, setNotes] = useState(false)
  const [review, setReview] = useState(null)
  const [applied, setApplied] = useState(was?.applied ?? null)
  usePack(tab, 'live', () => ({ ran, diff, error, view, applied }))
  const busy = step !== null

  const work = async (text, f) => {
    setStep(text); setError(null)
    try { return await f() } catch (e) { setError(String(e)) } finally { setStep(null) }
  }
  const compare = () => work('Comparando…', async () => setDiff(await call('sim_diff', { tab: tab.id })))
  const exec = async (sql, cursor) => {
    const r = await work('Ejecutando en la copia…', () => call('sim_run', { tab: tab.id, sql, cursor }))
    if (!r) return
    if (!r.length) return toast('No hay ninguna sentencia que ejecutar.')
    setRan((l) => [...l, ...r])
    const only = r.every((x) => x.is_query || x.error)
    setView(only ? 'log' : 'changes')
    await compare()
  }
  const run = (all) => {
    if (busy) return
    const picked = api.current.selection(), sql = picked.trim() ? picked : api.current.text()
    if (sql.trim()) exec(sql, all || picked.trim() ? null : api.current.cursor())
  }
  useEffect(() => { if (first.current?.trim()) exec(first.current, null); first.current = null }, [])
  useEffect(() => { if (on) api.current?.focus() }, [on])

  const drop = async (again) => {
    if (ran.length && !applied && !(await ask('confirm', { title: again ? 'Volver a empezar' : 'Descartar la simulación', text: `Se borra la copia temporal con lo que has probado. ${base} no cambia.`, action: again ? 'Volver a empezar' : 'Descartar', danger: true }))) return
    const ok = await work('Borrando la copia…', async () => { await call('sim_end', { tab: tab.id }); return true })
    if (ok) leave()
  }
  const look = () => work('Comprobando la base de datos real…', async () => setReview(await call('sim_review', { tab: tab.id })))
  const finish = async (r) => {
    setReview(null); setApplied(r)
    dispatchEvent(new CustomEvent('schema-changed', { detail: { id: tab.conn, db: tab.db } }))
    // Ya aplicada, la copia no sirve para nada más
    if (!r.error) await work('Borrando la copia…', () => call('sim_end', { tab: tab.id }))
  }
  const height = (h) => { set({ sqlHeight: h }); persist('sqlHeight', h) }
  const over = applied && !applied.error
  const warn = [...sim.notes]
  if (sim.sample) warn.unshift('Es una muestra: solo tiene parte de las filas, y no se puede aplicar.')
  else if (sim.partial) warn.unshift(`Es parcial: tiene ${plural(sim.tables, 'tabla', 'tablas')}, no toda la base de datos.`)

  if (over) return (
    <div class="pane"><div class="idle"><CircleCheck size={28} strokeWidth={1.5} /><p>Aplicado en {base}: {plural(applied.done, 'sentencia', 'sentencias')}.</p>
      {applied.backup && <p class="dim">Copia de seguridad: {applied.backup}</p>}{error && <p class="note err pre" role="alert">{error}</p>}
      {step ? <p class="dim">{step}</p> : <Btn icon={FlaskConical} onClick={leave}>Nueva simulación</Btn>}</div></div>
  )
  return (
    <>
      <div class="simbar" role="note"><FlaskConical size={17} strokeWidth={1.75} />
        <p><b>Simulación: esto no es la base de datos real.</b><span> Copia temporal de {base}{sim.place && sim.place !== c.name ? `, en ${sim.place}` : ''}.</span></p>
        <div class="acts2">{warn.length > 0 && <Btn kind="ghost" aria-expanded={notes} onClick={() => setNotes(!notes)}>{plural(warn.length, 'aviso', 'avisos')}</Btn>}
        <Btn kind="ghost" icon={RotateCcw} disabled={busy} onClick={() => drop(true)}>Volver a empezar</Btn>
        <Btn kind="ghost" icon={Trash2} disabled={busy} onClick={() => drop(false)}>Descartar</Btn>
        <Btn kind="pri" icon={Tick} disabled={busy || !ran.length} onClick={look}>Aplicar a la BD real…</Btn></div>
      </div>
      <Assist sim tab={tab} api={api} />
      <div class="composer" style={{ height: `${S.sqlHeight}px` }}>
        <Editor api={api} engine={c.engine} conn={tab.conn} db={tab.db} value={tab.sql ?? ''} label="SQL de la simulación" onRun={run} onChange={(sql) => { S.tabs.find((t) => t.id === tab.id).sql = sql; saveDrafts(true) }} />
        <div class="cfoot"><span class="dim">Se ejecuta solo en la copia</span><span class="grow" />
          <Btn icon={StepForward} kind="ghost" disabled={busy} onClick={() => run(true)} title="Ejecutar todo en la copia (Ctrl + Mayús + Intro)">Todo</Btn>
          <Btn icon={Play} disabled={busy} onClick={() => run(false)} title="Ejecutar en la copia la sentencia del cursor o la selección (Ctrl + Intro)">Probar</Btn></div>
      </div>
      <Resizer axis="y" label="Alto del editor" value={S.sqlHeight} min={120} max={() => innerHeight - 300} onChange={height} onReset={() => height(230)} />
      <div class="simtools"><Segmented label="Qué ver" value={view} onChange={setView} items={[['changes', 'Cambios'], ['log', `Ejecutado${ran.length ? ` (${ran.length})` : ''}`]]} /></div>
      <div class="simout">
        {notes && warn.length > 0 && <div class="note"><ul class="simnotes">{warn.map((n) => <li key={n}>{n}</li>)}</ul></div>}
        {error && <p class="note err pre" role="alert">{error}</p>}
        {applied?.error && <p class="note err pre" role="alert">{applied.error}{applied.backup ? `\n\nCopia de seguridad: ${applied.backup}` : ''}</p>}
        {ran.at(-1)?.error && <><p class="note err pre" role="alert">{ran.at(-1).error}</p><div class="simfix"><Fix tab={tab} sql={ran.at(-1).sql} error={ran.at(-1).error} /></div></>}
        {view === 'log' ? <Log ran={ran} /> : <Diff diff={diff} base={base} ran={ran} busy={busy} />}
      </div>
      {busy && <Busy step={step} stop={stop} />}
      {review && <Review tab={tab} base={base} r={review} onClose={() => setReview(null)} done={finish} />}
    </>
  )
}

const WHAT = { add: 'Nueva', change: 'Cambia', drop: 'Se elimina' }
const Counts = ({ d }) => <span class="counts">{d.add > 0 && <span class="tag add">{plural(d.add, 'nueva', 'nuevas')}</span>}{d.change > 0 && <span class="tag change">{plural(d.change, 'modificada', 'modificadas')}</span>}{d.drop > 0 && <span class="tag drop">{plural(d.drop, 'eliminada', 'eliminadas')}</span>}</span>

function Diff({ diff, base, ran, busy }) {
  const [open, setOpen] = useState(new Set())
  if (!diff) return busy ? null : <div class="idle"><FlaskConical size={28} strokeWidth={1.5} /><p>La copia está lista.</p><p class="dim">Escribe lo que quieras probar y aquí verás qué cambiaría.</p></div>
  const list = diff.items.map((i) => ({ ...i, id: `${i.kind}|${key(i)}`, shape: true }))
  for (const r of diff.rows) {
    const hit = list.find((o) => o.kind === 'table' && key(o) === key(r))
    if (hit) hit.rows = r.rows
    else if (r.rows.add + r.rows.change + r.rows.drop) list.push({ kind: 'table', schema: r.schema, name: r.name, id: `table|${key(r)}`, diffs: [], rows: r.rows })
  }
  if (!list.length) return <div class="idle"><CircleCheck size={28} strokeWidth={1.5} /><p>{ran.length ? 'Lo ejecutado no cambia nada.' : 'Todavía no hay cambios.'}</p></div>
  return (
    <>
      {diff.stale.length > 0 && <p class="note">La base de datos real cambió desde que se hizo la copia ({diff.stale.join(', ')}): parte de estas diferencias no son tuyas. Vuelve a empezar para verlo exacto.</p>}
      <table class="plain cmpt"><thead><tr><th>Objeto</th><th>Estructura</th><th>Filas</th></tr></thead>
        {list.map((o) => { const I = KIND[o.kind], is = open.has(o.id), more = o.diffs.length > 0 || o.rows?.samples?.length > 0; return (
          <tbody key={o.id} class={is ? 'open' : ''}>
            <tr><td><button type="button" class="obj" aria-expanded={is} disabled={!more} onClick={() => { const n = new Set(open); is ? n.delete(o.id) : n.add(o.id); setOpen(n) }}><ChevronRight size={14} class={`chev ${is ? 'open' : ''}`} /><I size={15} strokeWidth={1.75} /><b>{label(o)}</b></button></td>
              <td>{o.shape ? <span class={`tag ${o.status}`}>{WHAT[o.status]}</span> : <span class="dim">Igual</span>}</td><td>{o.rows && <Counts d={o.rows} />}</td></tr>
            {is && <tr class="detail"><td colSpan={3}><Detail o={{ ...o, note: '' }} d={o.rows && { ...o.rows, whole: false }} a="Así quedaría" b={`Ahora, en ${base}`} /></td></tr>}
          </tbody>) })}
      </table>
    </>
  )
}

function Log({ ran }) {
  const [at, setAt] = useState(null)
  if (!ran.length) return <div class="idle"><p class="dim">Todavía no has ejecutado nada.</p></div>
  const show = at ?? ran.findLastIndex((x) => x.is_query)
  return (
    <>
      {ran[show] && <Result key={show} r={ran[show]} />}
      <table class="plain simsteps"><thead><tr><th>Sentencia</th><th>Resultado</th><th class="num">Tiempo</th></tr></thead><tbody>
        {ran.map((x, i) => <tr key={i}><td><code title={x.sql}>{x.sql}</code></td><td>{x.error ? <span class="bad">{x.error}</span> : x.is_query ? <Btn kind="ghost" aria-pressed={i === show} onClick={() => setAt(i)}>{plural(x.total, 'fila', 'filas')}</Btn> : plural(x.affected, 'fila afectada', 'filas afectadas')}</td><td class="num">{x.error ? '' : `${num(x.ms)} ms`}</td></tr>)}
      </tbody></table>
    </>
  )
}

function Result({ r }) {
  const [active, setActive] = useState(r.rows.length ? { r: 0, c: 0 } : null)
  const [sel, setSel] = useState({ from: null, rows: new Set() })
  const cell = (i, c) => r.rows[i][c]
  return <div class="simgrid" style={{ height: `${Math.max(120, r.rows.length * 30 + 48)}px` }}><div class="gridwrap"><Grid name="sim" cols={r.columns} count={r.rows.length} {...{ cell, active, setActive, sel, setSel }} onOpen={(i, c) => ask('value', { col: r.columns[c], value: cell(i, c) })} empty="La consulta no devolvió filas." /></div></div>
}

function Review({ tab, base, r, onClose, done }) {
  const prod = conn(tab.conn).env === 'prod'
  const [backup, setBackup] = useState(true)
  const [seen, setSeen] = useState(false)
  const [typed, setTyped] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState(null)
  const can = !r.blocked && (!r.changed.length || seen) && (!prod || typed === base)
  const go = async () => {
    if (!can) return
    setBusy(true); setError(null)
    try { done(await call('sim_apply', { tab: tab.id, seen: r.changed, backup: backup ? `${base} ${stamp()}` : null })) } catch (e) { setError(String(e)); setBusy(false) }
  }
  return (
    <Modal help="simulate" wide title={`Aplicar en ${base}`} onClose={onClose} busy={busy} onSubmit={go} foot={<><Btn onClick={onClose} disabled={busy}>{r.blocked ? 'Cerrar' : 'Cancelar'}</Btn>{!r.blocked && <Btn kind="dan" type="submit" busy={busy} disabled={!can}>Aplicar a la BD real</Btn>}</>}>
      <div class="simreview">
        {r.blocked ? <p class="note err">{r.blocked}</p> : <>
          <p>Se ejecutará en {base}, en este orden:</p>
          <pre class="code">{r.sql.join(';\n')};</pre>
          <p class={r.atomic ? 'dim' : 'note'}>{r.atomic ? 'Se aplica todo o nada: si algo falla o afecta a otras filas que en la simulación, se deshace.' : 'Este motor confirma cada cambio de estructura al momento. Si algo falla a la mitad, lo anterior ya estará hecho y no se deshace solo.'}</p>
          {r.changed.length > 0 && <div class="note"><p>La base de datos real ha cambiado desde que hiciste la copia, así que el resultado puede ser distinto:</p><ul class="simnotes">{r.changed.map((x) => <li key={x}>{x}</li>)}</ul></div>}
          {r.changed.length > 0 && <Check checked={seen} disabled={busy} onChange={setSeen}>Lo he visto y quiero aplicarlo igualmente</Check>}
          {r.volatile.length > 0 && <p class="note">{r.volatile.length === 1 ? 'Una sentencia usa' : `${r.volatile.length} sentencias usan`} la hora, el azar o identificadores únicos: en la base de datos real darán otros valores.</p>}
          {r.notes.length > 0 && <div class="note"><p>Esto no estaba en la copia, y en la base de datos real sí puede actuar:</p><ul class="simnotes">{r.notes.map((x) => <li key={x}>{x}</li>)}</ul></div>}
          <Check checked={backup} disabled={busy} onChange={setBackup}>Guardar antes una copia de seguridad</Check>
          {prod && <Field label={`Es producción. Escribe ${base} para confirmar`}><input value={typed} onInput={(e) => setTyped(e.currentTarget.value)} spellcheck={false} /></Field>}
        </>}
        {error && <p class="note err pre" role="alert">{error}</p>}
      </div>
    </Modal>
  )
}
