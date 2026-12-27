import { useEffect, useMemo, useRef, useState } from 'preact/hooks'
import { AlignLeft, CircleCheck, CircleSlash, Copy, Download, FlaskConical, FolderOpen, Gauge, History, Maximize2, Play, Save, Square, Star, StepForward, Table2, TextSearch, Undo2 } from 'lucide-preact'
import { S, ask, call, confirmPending, conn, kindOf, locked, openMenu, patchTab, pending, persist, reloadDbs, runSql, saveDrafts, set, toast } from './store.js'
import { usePack } from './windows.js'
import { exportQuery, pickOpen, pickSave } from './files.js'
import { Badge } from './sidebar.jsx'
import { Btn, Help, IconBtn, Resizer, Select, useKey } from './ui.jsx'
import { Editor } from './editor.jsx'
import { Assist, Fix } from './ai.jsx'
import { Plan } from './explain.jsx'
import { Library, addFavorite, remember } from './library.jsx'
import { simulateWith } from './simulate.jsx'
import { Grid } from './grid.jsx'
import { equal, isBlob, num, parse, plural, sheet, textOf } from './values.js'

const last = new Map() // último valor de cada parámetro `:nombre`
/** Pide los valores de los parámetros que haya y los pone. Undefined si se cancela. */
async function fill(engine, w) {
  if (!w.sql.includes(':')) return w
  const names = await call('sql_params', { engine, ...w })
  if (!names.length) return w
  const values = await ask('params', { names, last })
  if (!values) return
  for (const n of names) last.set(n, values[n])
  return { sql: await call('bind_sql', { engine, ...w, values }), cursor: null }
}

/** Los cambios de un resultado apuntan a su tabla, no a una copia. */
const rejoin = (r) => { r.edits?.forEach((e, k) => { e.s = r.sources[JSON.parse(k)[0]] }); return r }

export function SqlTab({ tab, on }) {
  const { conn: id, db } = tab
  const c = conn(id)
  const api = useRef()
  const was = tab.was?.sql // llega de otra ventana
  const [results, setResults] = useState(() => was?.results?.map(rejoin) ?? null)
  const [pick, setPick] = useState(was?.pick ?? 0)
  const [busy, setBusy] = useState(false)
  const stop = useRef(false)
  const [plan, setPlan] = useState(was?.plan ?? null) // { sql, cursor, n }
  const [lib, setLib] = useState(false)
  usePack(tab, 'sql', () => !busy && { results, pick, plan })

  useEffect(() => { if (on) api.current?.focus() }, [on])

  /** La selección o, si no hay, todo el texto con la posición del cursor. */
  const wanted = () => { const s = api.current.selection(); return s.trim() ? { sql: s, cursor: null } : { sql: api.current.text(), cursor: api.current.cursor() } }
  const analyze = async () => { if (!wanted().sql.trim()) return toast('Escribe primero una consulta.'); const w = await fill(c.engine, wanted()); if (w) setPlan({ ...w, n: Date.now() }) }
  const simulate = async () => { const { sql } = wanted(); if (!sql.trim()) return toast('Escribe primero una consulta.'); const w = await fill(c.engine, { sql, cursor: null }); if (w) simulateWith(id, db || 'main', w.sql) }

  // Cada resultado recuerda su base: la pestaña puede cambiar de base después
  const show = (l) => { l.forEach((x) => { x.db = db }); pending.set(tab.id, 0); setResults(l) }
  const run = async (all) => {
    if (busy) return
    const w = wanted()
    if (!w.sql.trim() || !(await confirmPending([tab]))) return
    setBusy(true)
    stop.current = false
    try {
      const f = await fill(c.engine, all ? { ...w, cursor: null } : w)
      const r = f && (await runSql({ id, tab: tab.id, db, ...f }))
      if (!r) return setBusy(false) // no se confirmó
      if (!r.length) toast('No hay ninguna sentencia que ejecutar.')
      show(r)
      const bad = r.findIndex((x) => x.error)
      const last = r.findLastIndex((x) => x.is_query)
      setPick(bad >= 0 ? bad : last >= 0 ? last : r.length - 1)
      setPlan(null)
      if (r.length) {
        const sum = (k, f) => { const l = r.filter(f); return l.length ? l.reduce((n, x) => n + x[k], 0) : undefined }
        remember({ conn: id, db, sql: r.map((x) => x.sql).join(';\n'), ms: sum('ms', () => true), rows: sum('total', (x) => x.is_query), affected: sum('affected', (x) => !x.is_query && !x.error), error: bad < 0 ? undefined : stop.current ? 'Detenida' : r[bad].error })
      }
      const ddl = r.filter((x) => /^\s*(create|drop|alter|rename)\b/i.test(x.sql)).map((x) => x.sql.toLowerCase()).join('\n')
      if (ddl) {
        // En MySQL una sentencia puede cambiar otra base
        const also = c.engine === 'mysql' ? Object.keys(S.open[id]?.objects ?? {}).filter((d) => ddl.includes(d.toLowerCase())) : []
        for (const d of new Set([db, ...also])) if (d) dispatchEvent(new CustomEvent('schema-changed', { detail: { id, db: d } }))
        if (/\b(database|schema)\b/.test(ddl)) reloadDbs(id)
      }
    } catch (e) {
      show([{ sql: w.sql, error: String(e), columns: [], rows: [] }])
      setPick(0)
    }
    setBusy(false)
  }
  // Llega escrita desde «Ejecutar…» de una rutina
  useEffect(() => {
    if (!tab.auto || busy) return
    api.current.set(tab.auto)
    patchTab(tab.id, { auto: undefined })
    run(true)
  }, [tab.auto, busy])
  const cancel = () => { stop.current = true; call('cancel', { id, tab: tab.id }).catch((e) => toast(e, 'error')) }
  const setDb = async (v) => {
    await call('close_tab', { id, tab: tab.id }) // la conexión de la pestaña pertenece a una base
    patchTab(tab.id, { db: v })
    saveDrafts(true)
  }
  const load = async () => {
    try { const path = await pickOpen('SQL', 'sql', 'txt'); if (path) { api.current.set(await call('read_script', { path })); patchTab(tab.id, { title: path.split(/[\\/]/).pop() }) } } catch (e) { toast(e, 'error') }
  }
  const store = async () => {
    try { const path = await pickSave(tab.title.replace(/\.sql$/i, ''), 'sql'); if (path) { await call('write_script', { path, text: api.current.text() }); patchTab(tab.id, { title: path.split(/[\\/]/).pop() }); toast(`Guardado en ${path}`) } } catch (e) { toast(e, 'error') }
  }
  const height = (h) => { set({ sqlHeight: h }); persist('sqlHeight', h) }
  const r = results?.[pick]
  return (
    <><div class="tabbody sql">
      <Assist tab={tab} api={api} />
      <div class="composer" style={{ height: `${S.sqlHeight}px` }}>
        <Editor api={api} engine={c.engine} conn={id} db={db} value={tab.sql ?? ''} onRun={run} onChange={(sql) => { S.tabs.find((t) => t.id === tab.id).sql = sql; saveDrafts(true) }} />
        <div class="cfoot">
          <span class="chip"><Badge engine={kindOf(c)} />{c.engine === 'sqlite' ? c.name : (
            <Select label="Base de datos" value={db} placeholder="Elige una base de datos" disabled={busy} onChange={setDb} items={(S.open[id]?.dbs ?? []).map((d) => [d, d])} />
          )}</span>
          <IconBtn icon={History} label="Historial y favoritas" aria-pressed={lib} onClick={() => setLib(!lib)} />
          <IconBtn icon={Star} label="Guardar en favoritas" onClick={() => addFavorite({ ...wanted(), conn: id, db })} />
          <IconBtn icon={FolderOpen} label="Abrir archivo" onClick={load} />
          <IconBtn icon={Save} label="Guardar como archivo" onClick={store} />
          <IconBtn icon={TextSearch} label="Buscar y reemplazar (Ctrl + H)" onClick={() => api.current.find()} />
          <IconBtn icon={AlignLeft} label="Dar formato (Mayús + Alt + F)" onClick={() => api.current.format()} />
          <Help id="sql" />
          <span class="grow" />
          <Btn icon={Gauge} kind="ghost" onClick={analyze} title="Explica cómo se ejecuta la consulta y por qué es lenta, sin ejecutarla">Analizar</Btn>
          {!c.isar && <Btn icon={FlaskConical} kind="ghost" disabled={!db && c.engine !== 'sqlite'} onClick={simulate} title="Prueba el SQL en una copia y enseña qué cambiaría">Simular</Btn>}
          {busy ? <Btn icon={Square} onClick={cancel}>Detener</Btn> : <>
            <Btn icon={StepForward} kind="ghost" onClick={() => run(true)} title="Ejecutar todo (Ctrl + Mayús + Intro)">Todo</Btn>
            <Btn icon={Play} kind="pri" onClick={() => run(false)} title="Ejecutar la sentencia del cursor o la selección (Ctrl + Intro)">Ejecutar</Btn>
          </>}
        </div>
      </div>
      <Resizer axis="y" label="Alto del editor" value={S.sqlHeight} min={120} max={() => innerHeight - 260} onChange={height} onReset={() => height(230)} />
      {results?.length > 1 && !plan && (
        <div class="pills" role="tablist" aria-label="Resultados">{results.map((x, i) => (
          <button type="button" role="tab" key={i} aria-selected={i === pick} class={x.error ? 'bad' : ''} title={x.sql} onClick={() => setPick(i)}>{i + 1}. {x.error ? 'Error' : x.is_query ? plural(x.total, 'fila', 'filas') : plural(x.affected, 'afectada', 'afectadas')}</button>
        ))}</div>
      )}
      <div class={`out ${busy ? 'busy' : ''}`}>
        {plan ? <Plan key={plan.n} tab={tab} sql={plan.sql} cursor={plan.cursor} onClose={() => setPlan(null)} />
          : !r ? <div class="idle"><Table2 size={28} strokeWidth={1.5} /><p>Los resultados aparecerán aquí.</p><p class="dim">Ctrl + Intro ejecuta la sentencia donde está el cursor. Ctrl + Mayús + Intro ejecuta todo.</p></div>
          : r.error ? <div class="idle left"><p class="note err" role="alert">{stop.current ? 'Consulta detenida.' : r.error}</p><pre class="code">{r.sql}</pre>{!stop.current && <div><Fix tab={tab} sql={r.sql} error={r.error} /></div>}</div>
          : r.is_query ? <Result key={r} all={results} r={r} tab={tab} on={on} name={`q${tab.id}`} />
          : <div class="idle"><CircleCheck size={28} strokeWidth={1.5} /><p>{plural(r.affected, 'fila afectada', 'filas afectadas')}</p><p class="dim">{num(r.ms)} ms</p></div>}
      </div>
    </div>
    {lib && <Library tab={tab} use={(sql) => (api.current.text().trim() ? api.current.put(sql) : api.current.set(sql))} onClose={() => { setLib(false); api.current.focus() }} />}</>
  )
}

/** Filas de una consulta. Se pueden cambiar las celdas de las tablas cuya clave se vea en el resultado. */
function Result({ all, r, tab, on, name }) {
  const { conn: id } = tab, { db } = r
  const [active, setActive] = useState(r.rows.length ? { r: 0, c: 0 } : null)
  const [sel, setSel] = useState({ from: null, rows: new Set() })
  const [src, setSrc] = useState(r.sources)
  const [saving, setSaving] = useState(false)
  const [, draw] = useState(0)
  // Los cambios viven con el resultado: siguen ahí al mirar otro y volver
  const edits = (r.edits ??= new Map())
  useEffect(() => {
    if (r.sources || locked(id) || !r.rows.length || !r.columns.some((c) => c.from)) return
    let here = true
    call('result_sources', { id, db, from: r.columns.map((c) => c.from ?? null) }).then((s) => { r.sources = s; if (here) setSrc(s) }).catch(() => {}) // sin esto solo se puede leer
    return () => { here = false }
  }, [])
  const cols = useMemo(() => r.columns.map((c, i) => {
    const s = src?.find((x) => x.names[i]), f = s?.columns.find((x) => x.name === s.names[i])
    return { ...c, ty: f?.ty ?? c.ty, s, field: f, locked: !f || f.generated || s.key.includes(f.name) }
  }), [src])
  // La misma fila de una tabla puede salir varias veces al unirla con otra: cambian todas a la vez
  const keyOf = (i, s) => s.key.map((k) => [k, r.rows[i][s.names.indexOf(k)]])
  const spot = (i, c) => (cols[c].locked ? null : JSON.stringify([src.indexOf(cols[c].s), keyOf(i, cols[c].s), cols[c].field.name]))
  const cell = (i, c) => { const e = edits.size ? edits.get(spot(i, c)) : undefined; return e ? e.v : r.rows[i][c] }
  const dirty = (i, c) => edits.size > 0 && edits.has(spot(i, c))
  const count = () => { pending.set(tab.id, all.reduce((n, x) => n + (x.edits?.size ?? 0), 0)); draw((n) => n + 1); set({}) }
  const put = (list) => {
    for (const [i, c, text] of list) {
      const k = spot(i, c)
      // Sin fila al otro lado de un LEFT JOIN no hay nada que cambiar
      if (!k || keyOf(i, cols[c].s).some(([, v]) => v === null)) { if (k) toast(`Aquí no hay ninguna fila de ${cols[c].s.table.name} que cambiar.`); continue }
      const v = text === null ? null : parse(text, r.rows[i][c], cols[c].ty)
      equal(v, r.rows[i][c]) ? edits.delete(k) : edits.set(k, { v, s: cols[c].s, key: keyOf(i, cols[c].s), name: cols[c].field.name })
    }
    count()
  }
  const can = !!src?.length && !saving
  const drop = () => { edits.clear(); count() }
  const paste = (rows, r0, c0) => {
    if (!can) return
    const list = rows.flatMap((row, i) => row.map((x, j) => [r0 + i, c0 + j, x])).filter(([i, c]) => i < r.rows.length && c < cols.length && !cols[c].locked)
    if (!list.length) return toast('Ese campo no se puede cambiar aquí.')
    put(list.map(([i, c, x]) => [i, c, x === 'NULL' || (x === '' && cols[c].field.nullable && !/char|text|clob|enum/i.test(cols[c].ty)) ? null : sheet(x, cols[c].ty)]))
  }
  const save = async () => {
    if (!edits.size || saving || S.dialog) return
    const groups = new Map(), rows = new Set()
    for (const { v, s, key, name: f } of edits.values()) {
      const g = groups.get(s) ?? new Map(), k = JSON.stringify(key)
      if (!g.has(k)) g.set(k, { op: 'update', key, set: [] })
      g.get(k).set.push([f, v])
      groups.set(s, g)
      rows.add(`${src.indexOf(s)}${k}`)
    }
    const names = [...groups.keys()].map((s) => s.table.name)
    if (!(await ask('confirm', { id, title: 'Guardar los cambios', text: `Se ${rows.size === 1 ? 'va' : 'van'} a cambiar ${plural(rows.size, 'fila', 'filas')} de ${names.join(' y ')}, en ${conn(id).name}.`, action: 'Guardar cambios' }))) return
    setSaving(true)
    try {
      const open = await call('result_save', { id, tab: tab.id, db, groups: [...groups].map(([s, g]) => ({ table: s.table, changes: [...g.values()] })) })
      r.rows.forEach((row, i) => cols.forEach((_, c) => { if (dirty(i, c)) row[c] = cell(i, c) }))
      const n = edits.size
      drop()
      for (const s of groups.keys()) dispatchEvent(new CustomEvent('reload-table', { detail: { id, ...s.table } }))
      toast(`${plural(n, 'cambio guardado', 'cambios guardados')}.${open ? ' Tienes una transacción abierta: no será definitivo hasta que ejecutes COMMIT.' : ''}`)
    } catch (e) { toast(`No se guardó nada. ${e}`, 'error') } finally { setSaving(false) }
  }
  const latest = useRef()
  latest.current = save
  useKey((e) => {
    if (!on || S.dialog || S.palette || !(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== 's') return
    e.preventDefault()
    if (document.activeElement?.closest('.td')) document.activeElement.blur()
    setTimeout(() => latest.current(), 30)
  })
  const short = (i, c) => { const v = cell(i, c); return isBlob(v) && v.b.length < v.len * 2 }
  const full = (i, c) => { const { s, field } = cols[c]; return short(i, c) && s ? call('cell_value', { id, tab: tab.id, table: s.table, cols: s.columns, key: keyOf(i, s), col: field.name }) : cell(i, c) }
  const open = async (i, c) => {
    try {
      const value = await full(i, c), edit = can && !cols[c].locked
      const v = await ask('value', { col: cols[c], value, editable: edit })
      if (v !== undefined && edit && v !== textOf(value)) put([[i, c, v]])
    } catch (e) { toast(e, 'error') }
  }
  // Exportar vuelve a ejecutar la consulta: solo con las que no pueden modificar datos
  const safe = /^[\s(]*(select|show|values|table)\b/i.test(r.sql)
  return (
    <>
      <div class="gridwrap"><Grid name={name} cols={cols} count={r.rows.length} {...{ cell, short, full, dirty, active, setActive, sel, setSel }} onOpen={open} empty="La consulta no devolvió filas."
        onEdit={can ? (i, c, text) => put([[i, c, text]]) : undefined} onPaste={can ? paste : undefined}
        onMenu={(e, i, c) => openMenu(e, [{ icon: Maximize2, text: 'Abrir valor', run: () => open(i, c) }, { icon: Copy, text: 'Copiar valor', run: async () => { try { await navigator.clipboard.writeText(textOf(await full(i, c))) } catch (x) { toast(x, 'error') } } }, can && { icon: CircleSlash, text: 'Poner NULL', hint: 'Ctrl Mayús N', disabled: cols[c].locked, run: () => put([[i, c, null]]) }])} /></div>
      <div class="status">{edits.size > 0 ? (
        <><span class="pend">{plural(edits.size, 'cambio sin guardar', 'cambios sin guardar')}</span><span class="grow" /><Btn icon={Undo2} disabled={saving} onClick={drop}>Descartar</Btn><Btn kind="pri" busy={saving} onClick={save}>Guardar cambios</Btn></>
      ) : (
        <><span>{plural(r.total, 'fila', 'filas')}</span><span class="dim">{num(r.ms)} ms</span>{r.truncated && <span class="dim">Se muestran las primeras {num(r.rows.length)}</span>}{can && <span class="dim" title={`Doble clic en una celda. Se pueden cambiar los campos de ${src.map((s) => s.table.name).join(' y ')}, menos la clave.`}>Se puede editar</span>}<span class="grow" />{safe && <Btn icon={Download} kind="ghost" onClick={() => exportQuery(id, db, r.sql, r.total)}>Exportar</Btn>}</>
      )}</div>
    </>
  )
}
