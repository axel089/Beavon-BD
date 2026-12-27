import './compare.css'
import { useEffect, useMemo, useRef, useState } from 'preact/hooks'
import { ArrowLeftRight, ArrowRight, CalendarClock, ChevronRight, Columns3, Copy, Equal, Eye, GitCompareArrows, List, ListOrdered, Package, Rows3, SquareFunction, Table2, Workflow, Zap } from 'lucide-preact'
import { listen } from '@tauri-apps/api/event'
import { S, ask, call, conn, connect, kindOf, locked, patchTab, toast } from './store.js'
import { usePack } from './windows.js'
import { Badge, ENGINES } from './sidebar.jsx'
import { Btn, Check, Help, IconBtn, Select } from './ui.jsx'
import { equal, isBlob, isNull, num, plural, textOf } from './values.js'
import { KINDS, along, carried, carry, every, nameOf, picked, rowOn, setKind, setRow, wire } from './pick.js'

export const KIND = { table: Table2, view: Eye, trigger: Zap, type: List, procedure: Workflow, function: SquareFunction, event: CalendarClock, package: Package, 'package body': Package, sequence: ListOrdered }
/** Clases de rutina, en plural, para avisar de lo que se elimina. */
export const ROUTINES = { procedure: 'procedimientos', function: 'funciones', event: 'eventos', package: 'paquetes', 'package body': 'cuerpos de paquete', sequence: 'secuencias' }
const PLURAL = { view: 'Vistas', trigger: 'Triggers', type: 'Tipos propios', procedure: 'Procedimientos', function: 'Funciones', event: 'Eventos', package: 'Paquetes', 'package body': 'Cuerpos de paquete', sequence: 'Secuencias' }
export const NAME = { column: 'Campo', primary: 'Clave primaria', fk: 'Clave foránea', index: 'Índice', check: 'Restricción', options: 'Opciones', sql: 'Definición', values: 'Valores' }
const ONE = { table: 'la tabla', view: 'la vista', type: 'el tipo', procedure: 'el procedimiento', function: 'la función' }
const place = (p) => (p.db === 'main' && conn(p.id)?.engine === 'sqlite' ? conn(p.id).name : p.db)
const system = { mysql: ['information_schema', 'performance_schema', 'mysql', 'sys'] }

export function Side({ title, hint, value, disabled, writable, onChange }) {
  const c = conn(value.id)
  const dbs = S.open[value.id]?.dbs.filter((d) => !system[c?.engine]?.includes(d)) ?? []
  const pick = async (id) => {
    if (!id) return onChange({ id: '', db: '' })
    if (!(await connect(id, null, true))) return
    const n = conn(id)
    onChange({ id, db: n.engine === 'sqlite' ? 'main' : S.open[id].dbs.includes(n.database) ? n.database : '' })
  }
  return (
    <fieldset class="place"><legend>{title} <small>{hint}</small></legend>
      <div>{c && <Badge engine={kindOf(c)} />}
        <Select label={`Conexión de ${title.toLowerCase()}`} placeholder="Elige una conexión" value={value.id} onChange={pick} disabled={disabled || S.busy[value.id]} items={S.conns.filter((x) => !writable || !x.isar).map((x) => [x.id, x.name, { note: ENGINES[kindOf(x)] }])} />
        {c && c.engine !== 'sqlite' && <Select label={`Base de datos de ${title.toLowerCase()}`} placeholder="Elige una base de datos" value={value.db} onChange={(db) => onChange({ ...value, db })} disabled={disabled} items={dbs.map((d) => [d, d])} />}
      </div>
    </fieldset>
  )
}

export const stamp =() => { const d = new Date(), z = (n) => String(n).padStart(2, '0'); return `${d.getFullYear()}-${z(d.getMonth() + 1)}-${z(d.getDate())} ${z(d.getHours())}-${z(d.getMinutes())}-${z(d.getSeconds())}` }
const sum = (d) => (d ? d.add + d.change + d.drop : 0)
const keyOf = (o) => `${o.kind}|${o.schema}|${o.name}|${o.diffs?.[0]?.kind === 'sql' ? o.diffs[0].name : ''}`

export function CompareTab({ tab }) {
  const a = tab.a ?? { id: '', db: '' }, b = tab.b ?? { id: '', db: '' }
  const was = tab.was?.compare // llega de otra ventana
  const [res, setRes] = useState(was?.res ?? null) // { items, tables }
  const [data, setData] = useState(was?.data ?? {}) // "esquema|tabla" -> diferencia o { error }
  const [step, setStep] = useState(null) // { text, part? } avance; part de 0 a 1
  const [error, setError] = useState(was?.error ?? null)
  const [done, setDone] = useState(was?.done ?? null)
  const [off, setOff] = useState(was?.off ?? new Set()) // cambios de estructura desmarcados
  const [rows, setRows] = useState(was?.rows ?? {}) // filas marcadas de cada tabla; sin entrada, todas
  const [open, setOpen] = useState(was?.open ?? new Set())
  const [all, setAll] = useState(!!was?.all)
  const [backup, setBackup] = useState(was?.backup ?? true)
  const [working, setWorking] = useState(false)
  const [halting, setHalting] = useState(false) // se pidió detener y aún se está deshaciendo
  const turn = useRef(0)
  const kept = useRef(was?.kept ?? null) // lo marcado antes de invertir
  usePack(tab, 'compare', () => !step && !working && { res, data, error, done, off, rows, open, all, backup, kept: kept.current })
  // Dos bases de datos con el mismo nombre se distinguen por su conexión
  const [na, nb] = [a, b].map((p) => (place(a) === place(b) && a.id !== b.id && p.id ? `${place(p)} (${conn(p.id)?.name})` : place(p)))
  const ready = a.id && a.db && b.id && b.db && S.open[a.id] && S.open[b.id]
  const twin = ready && a.id === b.id && a.db === b.db

  const put = (p, marks = null) => { turn.current++; kept.current = marks; patchTab(tab.id, p); setRes(null); setData({}); setStep(null); setError(null); setDone(null); setOff(new Set()); setRows({}) }
  /** `seen`: tras igualar, los cambios que ya se habían visto; los que aparecen después quedan sin marcar. `marks`: lo marcado antes de invertir. */
  const compare = async ({ seen, marks, picks = rows } = {}) => {
    const n = ++turn.current
    const live = () => n === turn.current
    setRes(null); setData({}); setError(null)
    if (!seen) setDone(null) // lo que se dejó sin marcar sigue sin marcar
    setStep({ text: 'Comparando la estructura…' })
    try {
      const r = await call('compare_shape', { tab: tab.id, a, b })
      if (!live()) return
      const items = r.items.map((i) => ({ ...i, key: keyOf(i) }))
      if (seen) { const late = items.flatMap(ids).filter((k) => !seen.has(k)); if (late.length) markShape(late, false) }
      if (marks) {
        const gone = [], more = []
        for (const o of items) {
          const c = carry(marks, o), l = parts(o)
          if (l.length) o.diffs.forEach((d, i) => { if (!c.on[i] && l.includes(d)) gone.push(idOf(o, d)) })
          else if (!c.all) gone.push(o.key)
          more.push(...c.more.map((d) => `${what(d)} de ${o.name}`))
        }
        picks = Object.fromEntries(r.tables.map(([schema, name]) => [`table|${schema}|${name}|`, marks.get(nameOf({ kind: 'table', schema, name }))?.rows ?? every(false)]))
        setOff(new Set(gone)); setRows(picks)
        if (more.length) toast(`También se marcó ${more.join(', ')}: al revés van juntos.`)
      }
      // SQLite no tiene rutinas: que falten en el origen no quiere decir que sobren en el destino
      if (!seen && !marks && conn(a.id)?.engine === 'sqlite') markShape(items.filter((o) => ROUTINES[o.kind] && o.status === 'drop').map((o) => o.key), false)
      setRes(r)
      for (const [i, [schema, name]] of r.tables.entries()) {
        setStep({ text: `Comparando los datos: ${name} (${i + 1} de ${r.tables.length})`, part: i / r.tables.length })
        const key = `table|${schema}|${name}|`, p = picks[key]
        const d = await call('compare_rows', { tab: tab.id, a, b, schema, name, ids: p ? [...Object.keys(p.on), ...Object.keys(p.off)] : null }).catch((e) => ({ error: String(e) }))
        if (!live()) return
        if (d.gone?.length) {
          // Al revés no se reconocen todas las filas elegidas: no se marca ninguna, en vez de acertar a medias
          if (marks) { setRows((x) => ({ ...x, [key]: every(false) })); toast(`Vuelve a elegir las filas de ${name}: al invertir no se pudieron reconocer.`) }
          else setRows((x) => ({ ...x, [key]: d.gone.reduce((q, id) => { const { [id]: _, ...on } = q.on, { [id]: __, ...off } = q.off; return { ...q, on, off } }, x[key]) }))
        }
        setData((x) => ({ ...x, [`${schema}|${name}`]: d }))
      }
    } catch (e) { if (live()) setError(String(e)) }
    if (live()) setStep(null)
  }
  useEffect(() => {
    const u = listen('sync', (e) => setWorking((w) => { if (w) setStep({ text: `${e.payload}…` }); return w }))
    return () => u.then((f) => f())
  }, [])
  useEffect(() => { if (ready && !twin && !res && !step) compare({ marks: kept.current }) }, [a.id, a.db, b.id, b.db])

  // Una línea por objeto, con su estructura y sus datos
  const list = useMemo(() => {
    if (!res) return []
    const out = res.items.map((i) => ({ ...i, key: keyOf(i), shape: true }))
    for (const [schema, name] of res.tables) if (!out.some((o) => o.kind === 'table' && o.schema === schema && o.name === name)) out.push({ kind: 'table', schema, name, key: `table|${schema}|${name}|`, status: 'same', diffs: [], stmts: [] })
    const rank = Object.keys(KIND)
    return out.sort((x, y) => rank.indexOf(x.kind) - rank.indexOf(y.kind) || x.name.localeCompare(y.name))
  }, [res])
  const rowsOf = (o) => (o.kind === 'table' && o.status !== 'drop' ? data[`${o.schema}|${o.name}`] : null)
  const differs = (o) => o.shape || sum(rowsOf(o)) > 0 || rowsOf(o)?.error
  const shown = list.filter((o) => all || differs(o) || (!step && !rowsOf(o)))
  const pending = list.filter((o) => o.kind === 'table' && o.status !== 'drop' && !rowsOf(o)).length // sin comparar: se detuvo antes
  const same = list.filter((o) => !differs(o) && (o.kind !== 'table' || rowsOf(o))).length
  // Las partes de una tabla se eligen una a una; lo demás va entero
  const parts = (o) => (o.kind === 'table' && o.status !== 'drop' ? o.diffs.filter((d) => o.status !== 'add' || d.kind !== 'options') : [])
  const idOf = (o, d) => `${o.key}|${d.kind}|${d.name}`
  const ids = (o) => (!o.stmts.length ? [] : parts(o).length ? parts(o).map((d) => idOf(o, d)) : [o.key])
  const isOn = (o, d) => !off.has(idOf(o, d))
  const marked = (o) => ids(o).filter((k) => !off.has(k)).length
  const useShape = (o) => marked(o) > 0
  const allShape = (o) => marked(o) === ids(o).length
  const markShape = (list, v) => setOff((s) => { const n = new Set(s); list.forEach((k) => (v ? n.delete(k) : n.add(k))); return n })
  /** Marca también lo que falta en el destino y estos cambios necesitan: una tabla, un campo, un tipo, una vista o una rutina. */
  const pull = (diffs) => {
    const hit = new Map() // clave que se marca -> cómo se llama
    const walk = (l) => {
      for (const x of l.flatMap((d) => [d.needs, ...(d.also ?? [])])) {
        const to = x && list.find((t) => t.kind === x.kind && t.schema === x.schema && t.name === x.name)
        if (!to) continue
        const field = x.column && parts(to).find((d) => d.kind === 'column' && d.name === x.column)
        if (field ? isOn(to, field) || hit.has(idOf(to, field)) : to.status !== 'add' || useShape(to) || hit.has(ids(to)[0])) continue
        ;(field ? [idOf(to, field)] : ids(to)).forEach((k) => hit.set(k, field ? `el campo «${field.name}» de ${to.name}` : `${ONE[to.kind] ?? to.kind} ${to.name}`))
        walk(field ? [field] : to.diffs)
      }
    }
    walk(diffs)
    if (!hit.size) return
    markShape([...hit.keys()], true)
    toast(`También se marcó ${[...new Set(hit.values())].join(', ')}: hace falta para lo que marcaste.`)
  }
  const markPart = (o, d, v) => {
    const l = parts(o), hit = along(l, l.indexOf(d), v).filter((i) => l[i] !== d && isOn(o, l[i]) !== v)
    markShape([d, ...hit.map((i) => l[i])].map((x) => idOf(o, x)), v)
    if (v) pull([d, ...hit.map((i) => l[i])])
    if (hit.length) toast(`También se ${v ? 'marcó' : 'desmarcó'} ${hit.map((i) => what(l[i])).join(', ')}: ${hit.length === 1 ? 'va' : 'van'} con ${what(d)}.`)
  }
  // Un campo que aún no existe en el destino no cuenta al comparar filas, pero sus valores también hay que copiarlos
  const fresh = (o) => o.kind === 'table' && o.status === 'change' && o.stmts.length > 0 && rowsOf(o) && !rowsOf(o).error && o.diffs.some((d) => d.kind === 'column' && d.b === null && isOn(o, d))
  const moves = (o) => sum(rowsOf(o)) > 0 || fresh(o)
  const rowPicks = rows
  const pickOf = (o) => rows[o.key] ?? every(true)
  const markRows = (o, f) => setRows((r) => ({ ...r, [o.key]: f(r[o.key] ?? every(true)) }))
  const chosen = (o) => picked(pickOf(o), rowsOf(o))
  const canMove = (o) => moves(o) && (o.status !== 'add' || useShape(o))
  const useData = (o) => canMove(o) && (sum(chosen(o)) > 0 || (fresh(o) && pickOf(o).change))
  const allData = (o) => canMove(o) && sum(chosen(o)) === sum(rowsOf(o)) && (!fresh(o) || pickOf(o).change)
  const canShape = list.filter((o) => ids(o).length), canData = list.filter(canMove)
  const pickShape = list.filter(useShape), pickData = list.filter(useData)
  const markAll = (v) => { markShape(canShape.flatMap(ids), v); setRows(Object.fromEntries(list.filter((o) => o.kind === 'table').map((o) => [o.key, every(v)]))) }
  const nShape = pickShape.reduce((n, o) => n + marked(o), 0), nRows = pickData.reduce((n, o) => n + sum(chosen(o)), 0)
  const full = canShape.every(allShape) && canData.every(allData)
  const count = (st) => list.filter((o) => differs(o) && o.status === st).length
  const changed = list.filter(differs).length - count('add') - count('drop')
  const equalNow = res && !step && !pending && !list.some(differs)

  const stop = () => {
    if (working) setHalting(true)
    else { turn.current++; setStep(null) }
    for (const [k, p] of [['a', a], ['b', b]]) call('cancel', { id: p.id, tab: `${tab.id}:${k}:${p.db}` }).catch(() => {}) // solo ahorra trabajo al servidor
  }

  /** Cambia el sentido sin perder lo marcado. Lo que al revés no se reconoce queda sin marcar. */
  const invert = () => {
    const asIs = !off.size && Object.values(rows).every((p) => !wire(p)) // nadie ha elegido nada: se marca todo, como al empezar
    const some = list.filter((o) => ids(o).length || moves(o)).map((o) => {
      const one = parts(o).length, all = ids(o).length > 0 && allShape(o)
      return { ...o, on: o.diffs.map((d) => (one ? isOn(o, d) : all)), all: all && (o.status !== 'add' || !canMove(o) || allData(o)), rows: o.kind !== 'table' ? null : o.status === 'drop' ? every(all) : moves(o) ? pickOf(o) : every(false) }
    })
    put({ a: b, b: a }, asIs ? null : carried(some, kept.current))
  }

  /** Sentencias de lo marcado. Las de una tabla a medias se calculan en el momento. */
  const stmtsOf = async (l) => {
    const some = l.filter((o) => !allShape(o))
    const r = some.length ? await call('compare_shape', { tab: tab.id, a, b, only: some.map((o) => ({ schema: o.schema, name: o.name, parts: o.diffs.filter((d) => isOn(o, d)).map((d) => [d.kind, d.name]) })) }) : { items: [] }
    return [...l.filter(allShape), ...r.items].flatMap((o) => o.stmts)
  }

  const sync = async (only) => {
    let picks = rowPicks
    const shape = only ? pickShape.filter((o) => o === only) : pickShape
    const rows = only ? pickData.filter((o) => o === only) : pickData
    const gone = (kind) => shape.filter((o) => o.kind === kind && o.status === 'drop').map((o) => o.name)
    const tables = gone('table'), views = gone('view'), triggers = gone('trigger'), routines = Object.keys(ROUTINES).flatMap(gone), types = gone('type')
    const fields = shape.filter((o) => o.kind === 'table' && o.status === 'change').flatMap((o) => o.diffs.filter((d) => d.kind === 'column' && d.a === null && isOn(o, d)).map((d) => `${o.name}.${d.name}`))
    const cut = shape.filter((o) => o.kind === 'table').flatMap((o) => o.diffs.filter((d) => d.loses && d.a !== null && d.b !== null && isOn(o, d)).map((d) => `${o.name}.${d.name}`))
    const blank = rows.flatMap((o) => (rowsOf(o).loses ?? []).filter((c) => !fields.includes(`${o.name}.${c}`)).map((c) => `${o.name}.${c}`))
    const lost = rows.reduce((n, o) => n + chosen(o).drop, 0)
    const over = rows.reduce((n, o) => n + chosen(o).change, 0)
    // Se pregunta siempre: igualar escribe en la base de datos de destino
    const few = (l) => `${l.slice(0, 6).join(', ')}${l.length > 6 ? ` y ${l.length - 6} más` : ''}`
    const some = (what, l) => l.length > 0 && `Se eliminan ${what}: ${few(l)}.`
    const loss = [some('tablas con todas sus filas', tables), some('campos con sus valores', fields), some('vistas', views), some('triggers', triggers), some('rutinas', routines), some('tipos', types), cut.length > 0 && `Cambia el tipo y algún valor podría recortarse o redondearse: ${few(cut)}.`, blank.length > 0 && `Sin clave primaria las filas se sustituyen, y se pierden los valores de campos que solo tiene ${nb}: ${few(blank)}.`].filter(Boolean)
    const n = shape.reduce((n, o) => n + marked(o), 0), more = rows.reduce((n, o) => n + chosen(o).add, 0)
    const count = [more > 0 && plural(more, 'fila nueva', 'filas nuevas'), over > 0 && `${plural(over, 'fila', 'filas')} que se ${over === 1 ? 'sustituye' : 'sustituyen'}`, lost > 0 && `${plural(lost, 'fila', 'filas')} que se ${lost === 1 ? 'borra' : 'borran'} porque no ${lost === 1 ? 'está' : 'están'} en ${na}`].filter(Boolean)
    const text = [
      `Se va a modificar «${nb}»${nb === conn(b.id).name ? '' : `, en ${conn(b.id).name}`}. «${na}» no cambia.`,
      n > 0 && `Estructura en ${few(shape.map((o) => o.name))}: ${plural(n, 'cambio', 'cambios')}.`,
      rows.length > 0 && `Datos en ${few(rows.map((o) => o.name))}: ${count.length ? count.join(', ') : 'los valores de los campos nuevos'}.`,
      ...loss,
      backup ? 'Antes se guarda una copia de seguridad.' : 'No se guardará ninguna copia de seguridad.',
    ].filter(Boolean).join('\n')
    if (!(await ask('confirm', { id: b.id, title: only ? `¿Igualar ${only.name} en ${nb}?` : !full ? `¿Igualar lo marcado en ${nb}?` : `¿Dejar ${nb} igual que ${na}?`, text, action: 'Igualar', danger: loss.length > 0 || lost > 0 || (over > 0 && !backup) }))) return
    const seen = new Set(canShape.flatMap(ids))
    setWorking(true); setHalting(false); setError(null); setDone(null); setStep({ text: 'Preparando…' })
    try {
      const r = await call('sync', { tab: tab.id, a, b, stmts: await stmtsOf(shape), tables: rows.map((o) => ({ schema: o.schema, name: o.name, pick: wire(pickOf(o)) })), backup: backup ? `${place(b)} ${stamp()}` : null })
      setDone({ ...r, n })
      // Las filas elegidas una a una ya están: no cuentan para la próxima vez
      setRows(picks = Object.fromEntries(Object.entries(picks).map(([k, p]) => [k, rows.some((o) => o.key === k) ? { ...p, on: {} } : p])))
      setWorking(false)
      dispatchEvent(new CustomEvent('schema-changed', { detail: { id: b.id, db: b.db } }))
      await compare({ seen, picks })
    } catch (e) {
      setWorking(false)
      // Se compara de nuevo: parte de la estructura puede haber cambiado
      await compare({ seen, picks })
      setError(String(e))
    }
  }
  const showSql = async () => {
    const l = await stmtsOf(pickShape).catch((e) => toast(e, 'error'))
    if (!l) return
    // La misma regla con la que el servidor junta las sentencias: las de apoyo sobran si otra hace lo mismo
    const strong = new Set(l.filter((s) => !s.weak && s.key).map((s) => s.key))
    ask('text', { title: 'Cambios de estructura', text: l.filter((s) => s.sql && !(s.weak && strong.has(s.key))).sort((x, y) => x.phase - y.phase).map((s) => s.sql).filter((s, i, l) => l.indexOf(s) === i).join(';\n\n') + ';' })
  }
  const moreRows = async (o) => {
    const n = turn.current
    const d = await call('compare_rows', { tab: tab.id, a, b, schema: o.schema, name: o.name, limit: rowsOf(o).samples.length < 500 ? 500 : rowsOf(o).samples.length < 2000 ? 2000 : 10000 }).catch((e) => toast(e, 'error'))
    if (d && n === turn.current) setData((x) => ({ ...x, [`${o.schema}|${o.name}`]: d }))
  }

  const busy = !!step
  return (
    <div class="tabbody">
      <div class="versus">
        <Side title="Origen" hint="como debe quedar" value={a} disabled={working} onChange={(v) => put({ a: v })} />
        <IconBtn icon={ArrowLeftRight} label="Invertir origen y destino" disabled={working || (busy && !res) || (!a.id && !b.id)} onClick={invert} />
        <Side title="Destino" hint="se modifica" value={b} disabled={working} onChange={(v) => put({ b: v })} />
        <Btn icon={GitCompareArrows} onClick={() => compare()} disabled={!ready || twin || busy}>Comparar</Btn><Help id="compare" />
      </div>
      <div class="pane cmp">
        {twin && <p class="note err">Has elegido la misma base de datos en los dos lados. Cambia una de las dos.</p>}
        {error && <p class="note err pre" role="alert">{error}</p>}
        {done && <div class="note ok" role="status"><p>{equalNow ? `${nb} ya es igual que ${na}.` : 'Cambios aplicados.'} {plural(done.n, 'cambio de estructura', 'cambios de estructura')} y {plural(done.rows, 'fila', 'filas')}.</p>
          {done.backup && <p class="path">Copia de seguridad: {done.backup}<IconBtn icon={Copy} size={14} label="Copiar la ruta" onClick={() => navigator.clipboard.writeText(done.backup).then(() => toast('Ruta copiada.'))} /></p>}</div>}
        {pending > 0 && !busy && <p class="note">La comparación se detuvo: faltan los datos de {plural(pending, 'tabla', 'tablas')}. Pulsa Comparar para verlos todos.</p>}
        {!res && !busy && !error && !twin && <div class="idle"><GitCompareArrows size={28} strokeWidth={1.5} /><p>Elige dos bases de datos.</p><p class="dim">Verás qué cambia en su estructura y en sus datos, lado a lado, y podrás igualarlas con un clic. Pueden ser de motores distintos.</p></div>}
        {equalNow && !done && <div class="idle"><Equal size={28} strokeWidth={1.5} /><p>Las dos bases de datos son iguales.</p><p class="dim">{plural(res.tables.length, 'tabla comparada', 'tablas comparadas')}, estructura y datos.</p></div>}
        {res && !equalNow && <p class="dim" role={busy ? undefined : 'status'}>Se comparan las bases de datos completas: {[plural(res.tables.length, 'tabla del origen', 'tablas del origen'), `${num(same)} ${same === 1 ? 'objeto igual' : 'objetos iguales'}`, `${num(changed)} con diferencias`, count('add') > 0 && `${num(count('add'))} que ${count('add') === 1 ? 'falta' : 'faltan'}`, count('drop') > 0 && `${num(count('drop'))} de más`, pending > 0 && `${num(pending)} sin comparar aún`].filter(Boolean).join(', ')}.</p>}
        {canShape.length + canData.length > 0 && !conn(b.id)?.isar && <div class="marks"><Btn disabled={working || full} onClick={() => markAll(true)}>Marcar todo</Btn><Btn disabled={working || !pickShape.length && !pickData.length} onClick={() => markAll(false)}>Desmarcar todo</Btn><span class="dim">Abre una tabla para elegir campo por campo y fila por fila.</span></div>}
        {res && shown.length > 0 && (
          <table class="plain cmpt">
            <thead><tr><th>Objeto</th>
              <th><Check checked={canShape.length > 0 && canShape.every(allShape)} indeterminate={canShape.some(useShape) && !canShape.every(allShape)} disabled={working || !canShape.length} onChange={(v) => markShape(canShape.flatMap(ids), v)}>Estructura</Check></th>
              <th><Check checked={canData.length > 0 && canData.every(allData)} indeterminate={canData.some(useData) && !canData.every(allData)} disabled={working || !canData.length} onChange={(v) => canData.forEach((o) => markRows(o, () => every(v)))}>Datos</Check></th><th /></tr></thead>
            {shown.map((o) => { const I = KIND[o.kind], d = rowsOf(o), is = open.has(o.key), more = o.diffs.length > 0 || d?.samples?.length > 0; return (
              <tbody key={o.key} class={is ? 'open' : ''}>
                <tr>
                  <td><button type="button" class="obj" aria-expanded={is} disabled={!more} onClick={() => { const n = new Set(open); is ? n.delete(o.key) : n.add(o.key); setOpen(n) }}><ChevronRight size={14} class={`chev ${is ? 'open' : ''}`} /><I size={15} strokeWidth={1.75} /><b>{o.schema && o.schema !== 'public' ? `${o.schema}.` : ''}{o.name}</b></button></td>
                  <td>{!o.shape ? <span class="dim">Estructura igual</span> : o.stmts.length ? <Check checked={allShape(o)} indeterminate={useShape(o) && !allShape(o)} disabled={working} onChange={(v) => { markShape(ids(o), v); if (v) pull(o.diffs) }}><Tag s={o.status} o={o} b={nb} /></Check> : <Tag s="change" o={o} b={nb} />}</td>
                  <td>{o.kind !== 'table' || o.status === 'drop' ? null : !d ? <span class="dim">{busy ? 'Pendiente' : 'Sin comparar'}</span> : d.error ? <span class="bad" title={d.error}>{d.error}</span> : !moves(o) ? <span class="dim">{o.status === 'add' ? 'Sin filas que copiar' : 'Datos iguales'}</span> : (
                    <Check checked={allData(o)} indeterminate={useData(o) && !allData(o)} disabled={working || !canMove(o)} onChange={(v) => markRows(o, () => every(v))}>{sum(d) ? <Count d={d} /> : 'Valores de los campos nuevos'}</Check>)}</td>
                  <td class="ops">{differs(o) && !conn(b.id)?.isar && !d?.error && (o.stmts.length > 0 || sum(d) > 0) && <Btn kind="ghost" disabled={busy || !!locked(b.id) || !useShape(o) && !useData(o)} title={locked(b.id) || (useShape(o) || useData(o) ? 'Iguala lo marcado de esta línea' : 'Marca antes qué quieres igualar')} onClick={() => sync(o)}>Igualar</Btn>}</td>
                </tr>
                {is && <tr class="detail"><td colSpan={4}><Detail o={o} d={d} a={na} b={nb} pick={conn(b.id)?.isar ? null : {
                  working, parts: o.stmts.length ? parts(o) : [], on: (x) => isOn(o, x), mark: (x, v) => markPart(o, x, v), all: allShape(o), some: useShape(o), markAll: (v) => markShape(ids(o), v), can: ids(o).length > 0, n: marked(o), of: ids(o).length,
                  rows: pickOf(o), chosen: d && !d.error ? chosen(o) : null, canRows: canMove(o), allRows: allData(o), someRows: useData(o), fresh: fresh(o), markRows: (f) => markRows(o, f), more: () => moreRows(o),
                }} /></td></tr>}
              </tbody>
            ) })}
          </table>
        )}
        {res?.skipped.length > 0 && <section class="apart"><h3>No se puede igualar entre estos motores</h3><p class="dim">Usan algo que el otro motor no tiene o hace de otra forma. No se tocan.</p>
          {[['a', a], ['b', b]].map(([side, p]) => { const l = res.skipped.filter((x) => x.side === side); return l.length > 0 && <div key={side}><h4>{side === 'a' ? na : nb} <span class="dim">{ENGINES[kindOf(conn(p.id))]}</span></h4><ul>
            {Object.keys(PLURAL).map((k) => { const of = l.filter((x) => x.kind === k && !x.why), I = KIND[k]; return of.length > 0 && <li key={k}><I size={15} strokeWidth={1.75} /><b>{PLURAL[k]}</b><span>{of.slice(0, 30).map((x) => x.name).join(', ')}{of.length > 30 ? ` y ${of.length - 30} más` : ''}</span></li> })}
            {l.filter((x) => x.why).map((x) => { const I = KIND[x.kind]; return <li key={`${x.kind}|${x.schema}|${x.name}`}><I size={15} strokeWidth={1.75} /><b>{x.name}</b><span>{x.why}</span></li> })}
          </ul></div> })}</section>}
        {res?.notes.length > 0 && <section class="apart"><h3>Ten en cuenta</h3><ul>{res.notes.map((n) => <li key={n}><span>{n}</span></li>)}</ul></section>}
        {res && same > 0 && !equalNow && <Btn kind="ghost" onClick={() => setAll(!all)}>{all ? 'Ocultar lo que ya es igual' : `Mostrar también ${plural(same, 'objeto igual', 'objetos iguales')}`}</Btn>}
      </div>
      {(busy || !conn(b.id)?.isar && canShape.length + canData.length > 0) && <div class="status sync">
        {busy ? <>{step.part >= 0 && <i class="meter" style={{ transform: `scaleX(${step.part})` }} />}<span class="spin" /><span role="status">{step.text}</span><span class="grow" /><Btn onClick={stop} disabled={working && halting}>{working && halting ? 'Deteniendo…' : 'Detener'}</Btn></> : <>
          <Check checked={backup} onChange={setBackup}>Guardar copia antes</Check>
          <span class="way" title={`Se copia de ${na} a ${nb}. Solo cambia ${nb}`}>{na}<ArrowRight size={14} aria-label="hacia" /><b>{nb}</b></span><Btn icon={ArrowLeftRight} disabled={!!conn(a.id)?.isar} title={conn(a.id)?.isar ? `${na} es de solo lectura` : `Modificar ${na} en vez de ${nb}, sin perder lo marcado`} onClick={invert}>Invertir</Btn>
          <div class="go"><span class="dim" role="status">{!pickShape.length && !pickData.length ? 'Nada marcado' : <>{[nShape > 0 && plural(nShape, 'cambio', 'cambios'), nRows > 0 && plural(nRows, 'fila', 'filas'), !nRows && pickData.length > 0 && 'valores de campos nuevos'].filter(Boolean).join(' y ')}</>}</span>
          {pickShape.length > 0 && <Btn kind="ghost" onClick={showSql}>Ver SQL</Btn>}
          <Btn icon={ArrowRight} kind="pri" disabled={!!locked(b.id) || !pickShape.length && !pickData.length} title={locked(b.id)} onClick={() => sync()}>{!full || pending ? 'Igualar lo marcado' : `Dejar ${nb} igual que ${na}`}</Btn></div></>}
      </div>}
    </div>
  )
}

export const Tag = ({ s, o, b }) => <span class={`tag ${s}`}>{s === 'add' ? `Falta en ${b}` : s === 'drop' ? `Sobra en ${b}` : plural(o.diffs.length, 'diferencia', 'diferencias')}</span>
export const Count = ({ d }) => <span class="counts">{d.add > 0 && <span class="tag add">{plural(d.add, 'fila nueva', 'filas nuevas')}</span>}{d.change > 0 && <span class="tag change">{plural(d.change, 'fila distinta', 'filas distintas')}</span>}{d.drop > 0 && <span class="tag drop">{plural(d.drop, 'fila', 'filas')} de más</span>}</span>
const what = (d) => `${NAME[d.kind].toLowerCase()}${d.name && d.name.length < 60 ? ` «${d.name}»` : ''}`
const DOES = { add: 'Se agrega', change: 'Se cambia', drop: 'Se quita' }
const does = (x) => (x.b === null ? 'add' : x.a === null ? 'drop' : 'change')

/** Lo que cambia en un objeto, con la estructura y los datos en apartados distintos. Con `pick` se elige cada parte. */
export function Detail({ o, d, a, b, pick }) {
  const cols = o.diffs.filter((x) => x.kind === 'column' && (!pick?.can || o.status !== 'add' || pick.on(x))).length
  const story = o.status === 'add' ? (o.kind === 'table' ? `No existe en ${b}: se crea con ${plural(cols, 'campo', 'campos')}.` : `No existe en ${b}: se crea.`) : o.status === 'drop' ? `No existe en ${a}: se elimina de ${b}${o.kind === 'table' ? ' con todas sus filas' : ''}.` : `${plural(o.diffs.length, 'cambio', 'cambios')} en ${b}.`
  return (
    <div class="sbs">
      {o.note && <p class="note">{o.note}</p>}
      {o.diffs.length > 0 && <section class="aspect"><header><Head pick={pick?.can && pick} all={pick?.all} some={pick?.some} mark={pick?.markAll} icon={Columns3}>Estructura</Head>{pick && <span class="dim">{story}{pick.of > 1 && pick.n < pick.of ? ` Marcados ${pick.n} de ${pick.of}.` : ''}</span>}</header>
        <table class="pair"><thead><tr><th>{pick ? 'Cambio' : 'Parte'}</th><th>{a}</th><th>{b}</th></tr></thead><tbody>
        {o.diffs.map((x, i) => { const own = pick?.parts.includes(x), name = <>{NAME[x.kind]}<b>{['column', 'index', 'fk', 'check'].includes(x.kind) && x.name.length < 60 ? x.name : ''}</b>{pick && <span class={`tag ${does(x)}`}>{DOES[does(x)]}</span>}</>; return (
          <tr key={i} class={own && !pick.on(x) ? 'unpicked' : ''}><th>{own ? <Check checked={pick.on(x)} disabled={pick.working} onChange={(v) => pick.mark(x, v)}>{name}</Check> : name}</th><td class={x.a === null ? 'gap' : x.b === null ? 'add' : 'change'}><Words text={x.a} other={x.b} /></td><td class={x.b === null ? 'gap' : x.a === null ? 'drop' : 'change'}><Words text={x.b} other={x.a} /></td></tr>) })}
      </tbody></table></section>}
      {d?.samples?.length > 0 && <Rows d={d} a={a} b={b} pick={pick} />}
    </div>
  )
}

const Head = ({ pick, all, some, mark, disabled, icon: I, children }) => {
  const title = <span class="what"><I size={15} strokeWidth={1.75} /><b>{children}</b></span>
  return pick ? <Check checked={all} indeterminate={some && !all} disabled={pick.working || disabled} onChange={mark}>{title}</Check> : title
}

/** Resalta las palabras que no están en el otro lado. */
export function Words({ text, other }) {
  if (text === null) return <span class="dim">No existe</span>
  if (other === null || text.length > 4000) return <code>{text || 'Ninguna'}</code>
  const has = new Set(other.split(/(\s+|[(),])/))
  return <code>{text ? text.split(/(\s+|[(),])/).map((w, i) => (w.trim() && !has.has(w) ? <mark key={i}>{w}</mark> : w)) : 'Ninguna'}</code>
}

const show = (v) => (isNull(v) ? <span class="null">NULL</span> : isBlob(v) ? <span class="blob">0x{v.b}{v.b.length < v.len * 2 ? '…' : ''}</span> : textOf(v).slice(0, 200))

const ROW = { add: ['Nueva', 'nuevas: se agregan', 'nueva: se agrega'], change: ['Distinta', 'distintas: se cambian', 'distinta: se cambia'], drop: ['De más', 'de más: se borran', 'de más: se borra'] }

/** Las mismas filas en los dos lados, alineadas y con el desplazamiento unido. */
export function Rows({ d, a, b, pick }) {
  const [l, r] = [useRef(), useRef()]
  const [busy, setBusy] = useState(false)
  const join = (from, to) => () => { if (to.current.scrollLeft !== from.current.scrollLeft) to.current.scrollLeft = from.current.scrollLeft; if (to.current.scrollTop !== from.current.scrollTop) to.current.scrollTop = from.current.scrollTop }
  const each = pick && !d.whole // sin clave primaria no se sabe qué fila es cuál
  const total = sum(d), off = pick && !pick.canRows
  const nameOf = (s) => `${ROW[s.status][0]}: ${d.columns.slice(0, 3).map((c, j) => `${c} ${textOf((s.a ?? s.b)[j])}`).join(', ').slice(0, 120)}`
  const table = (side, name, me, it) => (
    <div><h4>{name}</h4><div class="half" ref={me} onScroll={join(me, it)} tabIndex={0} aria-label={`Filas de ${name}`}><table><thead><tr>{each && side === 'a' && <th class="ck" aria-label="Igualar" />}{d.columns.map((c) => <th key={c}>{c}</th>)}</tr></thead><tbody>
      {d.samples.map((s, i) => { const row = s[side], other = s[side === 'a' ? 'b' : 'a'], on = !each || rowOn(pick.rows, s); return <tr key={i} class={`${!row ? 'gap' : s.status === 'change' ? '' : s.status}${on ? '' : ' unpicked'}`}>{each && side === 'a' && <td class="ck"><Check checked={on} disabled={pick.working || off} aria-label={nameOf(s)} title={ROW[s.status][0]} onChange={(v) => pick.markRows((p) => setRow(p, s, v))} /></td>}{d.columns.map((c, j) => <td key={c} class={row && s.status === 'change' && !equal(row[j], other?.[j]) ? 'change' : ''}>{row ? show(row[j]) : '\u00a0'}</td>)}</tr> })}
    </tbody></table></div></div>
  )
  return (
    <section class="aspect"><header><Head pick={pick} all={pick?.allRows} some={pick?.someRows} disabled={off} mark={(v) => pick.markRows(() => every(v))} icon={Rows3}>Datos</Head>
      {pick && (each ? KINDS.filter((k) => d[k] || (k === 'change' && pick.fresh)).map((k) => <Check key={k} checked={d[k] ? pick.chosen[k] === d[k] : pick.rows[k]} indeterminate={d[k] > 0 && pick.chosen[k] > 0 && pick.chosen[k] < d[k]} disabled={pick.working || off} onChange={(v) => pick.markRows((p) => setKind(p, k, v))}>{d[k] ? `${num(d[k])} ${ROW[k][d[k] === 1 ? 2 : 1]}` : 'Valores de los campos nuevos'}</Check>) : <Count d={d} />)}</header>
      {off && <p class="dim">Marca antes la estructura: la tabla todavía no existe en {b}.</p>}
      <div class="halves">{table('a', a, l, r)}{table('b', b, r, l)}</div>
      {d.samples.length < total && <p class="dim">Se muestran {num(d.samples.length)} de {num(total)} filas distintas.{each ? ' Las que no se ven siguen lo que marques aquí arriba.' : ''} {pick && d.samples.length < 10000 && <Btn kind="ghost" disabled={busy || pick.working} onClick={() => { setBusy(true); pick.more().finally(() => setBusy(false)) }}>{busy ? 'Cargando…' : 'Mostrar más filas'}</Btn>}</p>}
      {d.whole && <p class="dim">La tabla no tiene clave primaria, así que no se puede elegir fila por fila: al igualar se sustituye todo su contenido.</p>}
    </section>
  )
}
