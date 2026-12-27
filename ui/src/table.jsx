import { useEffect, useMemo, useRef, useState } from 'preact/hooks'
import { ArrowDown, ArrowUp, CalendarClock, ChevronFirst, ChevronLast, ChevronLeft, ChevronRight, CircleSlash, Copy, CornerDownRight, Download, EqualNot, FunnelX, KeyRound, Link2, ListFilter, Maximize2, Pencil, Plus, RefreshCw, RotateCcw, Search, Trash2, Undo2, Upload, Waypoints, X } from 'lucide-preact'
import { S, addColumn, ask, call, change, confirmPending, conn, keepTab, label, locked, openMenu, openTable, pending, refresh, set, settle, toast } from './store.js'
import { usePack } from './windows.js'
import { catalog } from './complete.js'
import { exportData, importCsv } from './files.js'
import { Btn, Help, IconBtn, Segmented, Select, useKey } from './ui.jsx'
import { quote } from './sidebar.jsx'
import { isAuto, resetAuto } from './autodialog.jsx'
import { Editor } from './editor.jsx'
import { Grid } from './grid.jsx'
import { OPS, equal, isBlob, isNum, num, parse, plural, sheet, textOf, unquoted } from './values.js'

const ROWID = '__rowid__'

export function TableTab({ tab, on }) {
  const { conn: id, db, schema, name } = tab
  const table = useMemo(() => ({ db, schema, name }), [])
  const was = tab.was?.table // llega de otra ventana
  const [mode, setMode] = useState(was?.mode ?? (tab.q ? 'data' : 'shape')) // con filtro se viene a ver filas
  const [part, setPart] = useState(was?.part ?? 'cols') // aquí para volver a la misma sección tras mirar los datos
  const [info, setInfo] = useState(was?.info ?? null)
  const [error, setError] = useState(null)
  usePack(tab, 'table', () => ({ mode, part, info }))
  const load = async () => {
    try { const i = await call('table_info', { id, table }); setInfo(i); setError(null); return i } catch (e) { setError(String(e)) }
  }
  useEffect(() => {
    call('warm', { id, tab: tab.id, db }).catch(() => {}) // si no conecta, lo dirá la ficha
    if (!was?.info) load()
    // Cambios hechos desde el diagrama, otra pestaña o el comparador; no se pisan filas a medio editar
    const f = (e) => e.detail.id === id && e.detail.db === db && !pending.get(tab.id) && load()
    const g = (e) => e.detail.tab === tab.id && setMode('data')
    addEventListener('schema-changed', f)
    addEventListener('table-query', g)
    return () => { removeEventListener('schema-changed', f); removeEventListener('table-query', g) }
  }, [])
  const again = async () => { if (await confirmPending([tab])) load() } // al releer se pierden las filas a medio editar
  useEffect(() => { if (error || (info && mode !== 'data')) settle(tab.id) }, [error, info, mode])
  useKey((e) => { if (on && mode !== 'data' && e.key === 'F5' && !S.dialog && !S.palette) refresh(id, again) })
  if (error) return <div class="fail"><h2>No se pudo abrir {name}</h2><p>{error}</p><Btn icon={RefreshCw} onClick={load}>Reintentar</Btn></div>
  return (
    <div class="tabbody modes">
      <Segmented label="Vista" value={mode} onChange={setMode} items={[['shape', 'Estructura'], ['data', 'Datos'], ['ddl', 'SQL']]} />
      <Data hidden={mode !== 'data'} {...{ tab, id, table, info }} on={on && mode === 'data'} />
      {mode !== 'data' && !info && <><div class="bar" /><Skeleton /></>}
      {mode === 'shape' && info && <Shape {...{ id, table, info, part, setPart, again }} reload={load} />}
      {mode === 'ddl' && info && <><div class="bar"><span class="grow" /><Btn icon={Copy} onClick={() => navigator.clipboard.writeText(info.ddl).then(() => toast('SQL copiado.'))}>Copiar</Btn></div><div class="pane"><Editor readOnly engine={conn(id).engine} value={info.ddl} label="Definición" /></div></>}
    </div>
  )
}

const none = () => ({ edits: new Map(), added: [], gone: new Set() })

const Chip = ({ open, remove, children }) => (
  <span class="chip"><button type="button" title="Editar los filtros" onClick={open}>{children}</button><IconBtn icon={X} size={13} label="Quitar este filtro" onClick={remove} /></span>
)

const ALL = { filter: '', search: '', conds: [], any: false }
function Data({ hidden, tab, id, table, info, on }) {
  const was = tab.was?.data
  const [res, setRes] = useState(was?.res ?? null)
  const [total, setTotal] = useState(was?.total ?? null)
  const [dates, setDates] = useState(was?.dates ?? []) // columnas de números que se ven como fecha
  const [q, setQ] = useState({ ...ALL, sort: null, desc: false, offset: 0, ...tab.q, ...was?.q })
  const [draft, setDraft] = useState(was?.draft ?? { ...ALL, ...tab.q })
  const [refs, setRefs] = useState([]) // tablas que apuntan a esta
  const [showFilter, setShowFilter] = useState(!!was?.showFilter)
  const [error, setError] = useState(null)
  const [busy, setBusy] = useState(false)
  const [saving, setSaving] = useState(false)
  const [d, setD] = useState(was?.d ?? none)
  const [active, setActive] = useState(was?.active ?? null)
  const [sel, setSel] = useState({ from: null, rows: new Set() })
  const [counting, setCounting] = useState(false)
  const [slow, setSlow] = useState(false)
  const turn = useRef(0)
  const tally = useRef(0)
  const halted = useRef(false) // se pulsó «Detener»
  const live = useRef({ rows: 0, count: 0 }) // lecturas en marcha
  const search = useRef()

  const page = useRef(was?.page ?? S.prefs.page) // la de la última carga; el ajuste se aplica en la siguiente
  const view = (v) => ({ ...v, limit: page.current })
  const stop = (what) => call('cancel', { id, tab: what === 'count' ? `${tab.id}:count` : tab.id }).catch((e) => toast(e, 'error'))
  // Lo que ya no interesa se detiene en el servidor: si no, lo nuevo esperaría a que terminara
  const track = async (what, now, f) => {
    if (live.current[what]) await stop(what)
    if (!now()) return
    live.current[what]++
    try { return await f() } finally { live.current[what]-- }
  }
  const count = async (v) => {
    const n = ++tally.current
    const now = () => n === tally.current
    setTotal(null)
    setCounting(true)
    try {
      const t = await track('count', now, () => call('count', { id, tab: tab.id, table, cols: info.columns, view: view(v) }))
      if (now()) setTotal(t)
    } catch { /* detenido o con un filtro que no vale: el error ya sale al leer las filas */ } finally {
      if (now()) setCounting(false)
    }
  }
  const halt = () => { halted.current = true; stop('rows'); stop('count') }
  const load = async (v = q, recount = true) => {
    halted.current = false
    const n = ++turn.current
    page.current = S.prefs.page
    setBusy(true)
    if (recount) count(v)
    try {
      const r = await track('rows', () => n === turn.current, () => call('browse', { id, tab: tab.id, table, cols: info.columns, key: info.key, view: { ...view(v), wide: info.wide, total: recount ? null : total } }))
      if (n !== turn.current) return
      setRes(r)
      setError(null)
      setD(none())
      setSel({ from: null, rows: new Set() })
      setActive(r.rows.length ? { r: 0, c: 0 } : null)
    } catch (e) {
      if (n === turn.current) setError(halted.current ? `Lectura detenida.${res ? ' Las filas que ves son las de antes.' : ''}` : String(e))
    } finally {
      if (n === turn.current) setBusy(false)
    }
  }
  // «Detener» solo aparece si la lectura tarda
  useEffect(() => {
    if (!busy) return setSlow(false)
    const t = setTimeout(() => setSlow(true), 700)
    return () => clearTimeout(t)
  }, [busy])
  // También al cambiar la estructura: las columnas pueden ser otras
  // Las filas no se piden hasta que se miran
  const [seen, setSeen] = useState(!hidden || !!was?.res)
  useEffect(() => { if (!hidden) setSeen(true) }, [hidden])
  const ready = useRef(!!was?.res) // sus filas ya vinieron con ella
  useEffect(() => {
    if (!info || !seen) return
    if (!ready.current) return void load()
    ready.current = false
    if (total === null) count(q)
  }, [info, seen])
  // A media lectura se vuelve a leer allí: si hay una en marcha, no hay cambios sin guardar
  usePack(tab, 'data', () => !saving && { q, draft, dates, showFilter, ...(res && !busy && { res, total, d, active, page: page.current }) })
  useEffect(() => { if (res || error) settle(tab.id) }, [res, error])
  const reload = async () => { if (await confirmPending([tab])) load() }
  useEffect(() => {
    const f = (e) => { const x = e.detail; if (x.id === id && x.db === table.db && x.schema === table.schema && x.name === table.name && seen && !pending.get(tab.id)) load() }
    addEventListener('reload-table', f)
    return () => removeEventListener('reload-table', f)
  }, [info, q, seen])

  const go = async (p, recount) => {
    if (!(await confirmPending([tab]))) return false
    const v = { ...q, ...p }
    if (v.filter || v.search || v.conds.length) keepTab(tab.id)
    setQ(v)
    load(v, recount)
    return true
  }

  // Abierta desde otra tabla o desde la búsqueda en toda la base, con su filtro
  useEffect(() => {
    const f = async (e) => { if (e.detail.tab !== tab.id) return; if (!info || !seen) return setQ({ ...q, ...ALL, ...e.detail.q, offset: 0 }), setDraft({ ...ALL, ...e.detail.q }); if ((await go({ ...ALL, ...e.detail.q, offset: 0 }, true))) { setDraft({ ...ALL, ...e.detail.q }); setShowFilter(false) } }
    addEventListener('table-query', f)
    return () => removeEventListener('table-query', f)
  }, [info, q, seen])
  useEffect(() => {
    if (!info || info.view) return
    let here = true
    catalog(id, table.db).then((l) => here && setRefs(l.flatMap((t) => t.fks.filter((f) => f.table === table.name && (conn(id).engine === 'mysql' ? f.schema === table.db : (f.schema || t.schema) === table.schema)).map((f) => ({ ...f, from: t })))))
    return () => { here = false }
  }, [info])

  const n = d.edits.size + d.added.length + d.gone.size
  pending.set(tab.id, n)
  useEffect(() => { if (n) keepTab(tab.id); set({}) }, [n > 0]) // la pestaña marca los cambios sin guardar

  const skip = res?.columns[0]?.name === ROWID ? 1 : 0
  const cols = useMemo(() => (res?.columns ?? []).slice(skip).map((c) => {
    const i = info?.columns.find((x) => x.name === c.name)
    return { ...c, ty: i?.ty || c.ty, locked: i?.generated, pk: i?.pk, date: dates.includes(c.name) }
  }), [res?.columns, dates])
  // Sin filas no hay columnas en la respuesta: se toman de la estructura
  const shown = cols.length ? cols : (info?.columns ?? []).map((c) => ({ name: c.name, ty: c.ty, locked: c.generated }))
  const base = res?.rows.length ?? 0
  // Mientras cargan otras filas no se edita: los cambios se perderían al llegar
  const editable = !!info?.key.length && !locked(id) && !busy
  const writable = !!info?.key.length && !locked(id)
  const orig = (r, c) => res.rows[r]?.[c + skip]
  const cell = (r, c) => {
    if (r >= base) return d.added[r - base]?.[shown[c].name]
    const e = d.edits.get(r)
    return e && shown[c].name in e ? e[shown[c].name] : orig(r, c)
  }
  const keyOf = (r) => info.key.map((k) => [k, res.rows[r][res.columns.findIndex((c) => c.name === k)]])
  // De los valores largos solo llega el principio; el resto se pide al abrirlos, copiarlos o duplicarlos
  const cuts = useMemo(() => new Set((res?.cut ?? []).map(([r, c]) => `${r}:${c - skip}`)), [res])
  const short = (r, c) => {
    const v = r < base && !dirty(r, c) ? orig(r, c) : null
    return cuts.has(`${r}:${c}`) ? v !== null : isBlob(v) && v.b.length < v.len * 2
  }
  const full = (r, c) => (short(r, c) && info.key.length ? call('cell_value', { id, tab: tab.id, table, cols: info.columns, key: keyOf(r), col: shown[c].name }) : cell(r, c))
  const dirty = (r, c) => (r >= base ? shown[c].name in (d.added[r - base] ?? {}) : shown[c].name in (d.edits.get(r) ?? {}))
  const rowState = (r) => (r >= base ? 'added' : d.gone.has(r) ? 'deleted' : '')

  /** Cambia varias celdas a la vez: [fila, columna, texto o null]. Las filas que pasan del final son nuevas. */
  const put = (list) => {
    const edits = new Map(d.edits), added = [...d.added]
    for (const [r, c, text] of list) {
      const k = shown[c].name
      const v = text === null ? null : parse(text, r < base ? orig(r, c) : undefined, shown[c].ty)
      if (r >= base) { while (added.length <= r - base) added.push({}); added[r - base] = { ...added[r - base], [k]: v }; continue }
      const e = { ...edits.get(r), [k]: v }
      if (equal(v, orig(r, c))) delete e[k]
      Object.keys(e).length ? edits.set(r, e) : edits.delete(r)
    }
    setD({ ...d, edits, added })
  }
  const edit = (r, c, text) => put([[r, c, text]])
  /** Lo copiado de Excel cae desde la celda activa. Si trae los nombres de los campos arriba, son filas nuevas. */
  const paste = (rows, r0, c0) => {
    if (!editable) return toast(locked(id) ? `${locked(id)} y no admite cambios.` : busy ? 'Espera a que terminen de llegar las filas.' : 'Aquí no se puede pegar: la tabla no tiene clave primaria.')
    if (rows.length > 5000) return toast('Son más de 5.000 filas. Guárdalas como CSV y usa «Importar CSV», que va mucho más rápido.')
    const field = (c) => info.columns.find((x) => x.name === shown[c].name)
    const at = (name) => shown.findIndex((c) => c.name.toLowerCase() === name.trim().toLowerCase())
    const head = rows.length > 1 && rows[0].every((x) => at(x) >= 0)
    let to = rows[0].map((x, i) => (head ? at(x) : c0 + i))
    if (head) { rows = rows.slice(1); r0 = base + d.added.length; to = to.map((c) => (isAuto(field(c)) ? -1 : c)) }
    // Un solo valor llena las filas seleccionadas
    else if (rows.length === 1 && rows[0].length === 1 && sel.rows.size > 1) { const v = rows[0]; const all = [...sel.rows].sort((a, b) => a - b); rows = all.map(() => v); r0 = all }
    const list = []
    let lost = 0
    rows.forEach((row, i) => {
      const r = Array.isArray(r0) ? r0[i] : r0 + i
      if (rowState(r) === 'deleted' && r < base) return
      row.forEach((x, j) => {
        const c = to[j] ?? c0 + j
        if (c < 0) return
        if (c >= shown.length || shown[c].locked) return void lost++
        const ty = shown[c].ty, text = /char|text|clob|enum/i.test(ty)
        if (x === '' && r >= base) return // que ponga su valor por defecto
        list.push([r, c, x === 'NULL' || (x === '' && !text && field(c)?.nullable) ? null : sheet(x, ty)])
      })
    })
    if (!list.length) return toast('No había nada que pegar aquí.')
    put(list)
    const all = [...new Set(list.map(([r]) => r))], fresh = all.filter((r) => r >= base + d.added.length).length
    const old = all.length - fresh
    if (lost || (fresh && !head)) toast(`${[old && plural(old, 'fila cambiada', 'filas cambiadas'), fresh && plural(fresh, 'fila nueva', 'filas nuevas')].filter(Boolean).join(' y ')}. Revísalo y pulsa «Guardar cambios».${lost ? ` ${plural(lost, 'celda se quedó', 'celdas se quedaron')} fuera: ahí no hay ningún campo que se pueda escribir.` : ''}`)
    setSel({ from: null, rows: new Set() })
    setActive({ r: all[0], c: list[0][1] })
  }
  const add = async (from) => {
    const row = {}
    if (from !== undefined) {
      try {
        for (const [i, c] of shown.entries()) if (!info.columns.find((x) => x.name === c.name)?.pk && !c.locked) row[c.name] = await full(from, i)
      } catch (e) { return toast(e, 'error') }
    }
    setD({ ...d, added: [...d.added, row] })
    setActive({ r: base + d.added.length, c: Math.max(0, shown.findIndex((c) => !c.pk && !c.locked)) })
    document.getElementById(`g${tab.id}`)?.focus()
  }
  const remove = () => {
    const rows = sel.rows.size ? [...sel.rows] : active ? [active.r] : []
    const gone = new Set(d.gone)
    const edits = new Map(d.edits)
    const back = rows.every((r) => r < base && gone.has(r))
    rows.filter((r) => r < base).forEach((r) => { back ? gone.delete(r) : gone.add(r); edits.delete(r) })
    const added = d.added.filter((_, i) => !rows.includes(base + i))
    setD({ edits, gone, added })
    if (active && active.r >= base + added.length) setActive(base + added.length ? { ...active, r: base + added.length - 1 } : null)
    setSel({ from: null, rows: new Set() })
  }
  const save = async () => {
    if (!n || saving || busy || S.dialog) return // dos Ctrl + S seguidos no preguntan dos veces
    // Primero los borrados: liberan claves que otra fila puede reutilizar
    const changes = [
      ...[...d.gone].map((r) => ({ op: 'delete', key: keyOf(r) })),
      ...[...d.edits].map(([r, e]) => ({ op: 'update', key: keyOf(r), set: Object.entries(e) })),
      ...d.added.map((a) => ({ op: 'insert', set: Object.entries(a) })),
    ]
    const { size } = d.gone
    const parts = [d.added.length && plural(d.added.length, 'fila nueva', 'filas nuevas'), d.edits.size && plural(d.edits.size, 'fila cambiada', 'filas cambiadas'), size && plural(size, 'fila borrada', 'filas borradas')].filter(Boolean)
    const sure = await ask('confirm', {
      id, title: `Guardar en ${label(table)}`, danger: size > 0,
      text: `Se va a guardar en ${label(table)}${conn(id).engine === 'sqlite' ? '' : `, de ${table.db}`} (${conn(id).name}): ${parts.join(', ').replace(/, ([^,]*)$/, ' y $1')}.${size ? ' Las filas borradas no se pueden recuperar.' : ''}`,
      action: size ? `Guardar y borrar ${plural(size, 'fila', 'filas')}` : 'Guardar cambios',
    })
    if (!sure) return
    setSaving(true)
    try {
      await call('save_rows', { id, tab: tab.id, table, changes })
      toast(plural(n, 'cambio guardado', 'cambios guardados') + '.')
      await load(q, d.added.length + d.gone.size > 0)
    } catch (e) {
      toast(`No se guardó nada. ${e}`, 'error')
    } finally {
      setSaving(false)
    }
  }
  // El atajo puede llegar con una celda en edición: primero se confirma
  const latest = useRef()
  latest.current = save
  const saveNow = () => {
    if (document.activeElement?.closest('.td')) document.activeElement.blur()
    setTimeout(() => latest.current(), 30)
  }
  const openValue = async (r, c) => {
    const can = editable && !shown[c].locked && rowState(r) !== 'deleted'
    let value
    try { value = await full(r, c) } catch (e) { return toast(e, 'error') }
    const v = await ask('value', { col: shown[c], value, editable: can, partial: short(r, c) && !info.key.length })
    if (v !== undefined && can && v !== textOf(value)) edit(r, c, v)
  }
  // Filtros y orden rápidos sobre un campo; `v` es el valor pulsado, si sirve para filtrar
  const by = async (cond) => {
    const dup = (x) => x.col === cond.col && x.op === cond.op && (q.any || ['ne', 'has'].includes(cond.op) ? x.value === cond.value : true)
    // Cumpliéndolas todas, un campo no puede ser igual a dos valores: el nuevo sustituye al anterior
    const clash = (x) => !q.any && x.col === cond.col && ['eq', 'null'].includes(cond.op)
    apply({ conds: [...q.conds.filter((x) => !dup(x) && !clash(x)), cond] })
  }
  const apply = async (p) => {
    if (await go({ ...p, offset: 0 }, true)) setDraft((s) => ({ ...s, ...p }))
  }
  const quick = (c, v) => {
    const col = shown[c].name
    const t = v == null ? '' : textOf(v)
    const cut = `«${t.length > 24 ? `${t.slice(0, 24)}…` : t}»`.replace(/\s+/g, ' ')
    const has = v != null && t !== ''
    const order = has && (shown[c].num || isNum(v) || /date|time|year/i.test(shown[c].ty))
    const f = (op, value = t) => () => by({ col, op, value })
    return [
      v !== undefined && { icon: ListFilter, text: v === null ? `Filtrar ${col}: es NULL` : `Filtrar por ${cut}`, run: v === null ? f('null', '') : f('eq') },
      v !== undefined && { icon: EqualNot, text: v === null ? 'No es NULL' : `Distinto de ${cut}`, run: v === null ? f('notnull', '') : f('ne') },
      has && !order && { icon: Search, text: `Contiene ${cut}`, run: f('has') },
      has && order && { icon: ChevronRight, text: `Mayor que ${cut}`, run: f('gt') },
      has && order && { icon: ChevronLeft, text: `Menor que ${cut}`, run: f('lt') },
      { icon: Pencil, text: `Filtrar ${col} por otro valor…`, run: async () => { const x = await ask('filter', { col, ty: shown[c].ty, value: t }); if (x) by({ col, ...x }) } },
      v !== null && { icon: CircleSlash, text: `${col} es NULL`, run: f('null', '') },
      '-',
      { icon: ArrowUp, text: `Ordenar por ${col}, ascendente`, disabled: q.sort === col && !q.desc, run: () => go({ sort: col, desc: false, offset: 0 }, false) },
      { icon: ArrowDown, text: `Ordenar por ${col}, descendente`, disabled: q.sort === col && q.desc, run: () => go({ sort: col, desc: true, offset: 0 }, false) },
      q.sort && { icon: X, text: 'Quitar orden', run: () => go({ sort: null, desc: false, offset: 0 }, false) },
      filters > 0 && { icon: FunnelX, text: 'Quitar filtros', run: clear },
      // El archivo Isar no dice qué números son fechas
      conn(id).isar && shown[c].ty === 'INTEGER' && { icon: CalendarClock, text: dates.includes(col) ? `Ver ${col} como número` : `Ver ${col} como fecha`, run: () => setDates(dates.includes(col) ? dates.filter((x) => x !== col) : [...dates, col]) },
    ].filter(Boolean)
  }
  // Saltar por las relaciones: de una clave foránea a su fila, y de una fila a las que la usan
  const links = useMemo(() => new Map((info?.fks ?? []).flatMap((f) => f.columns.map((c) => [c, f]))), [info])
  const value = (r, name) => { const c = shown.findIndex((x) => x.name === name); return c < 0 ? undefined : cell(r, c) }
  const follow = (r, names, to, there) => {
    const vals = names.map((n) => value(r, n))
    if (vals.some((v) => v == null)) return
    return () => openTable(id, there.db, { schema: there.schema, name: there.name, view: false }, {
      conds: to.flatMap((col, i) => (isBlob(vals[i]) ? [] : { col, op: 'eq', value: textOf(vals[i]) })),
      // Una clave en bytes no se puede comparar con su texto
      filter: to.flatMap((col, i) => (isBlob(vals[i]) ? `${quote(id, { name: col })} = ${{ mysql: `0x${vals[i].b}`, postgres: `'\\x${vals[i].b}'`, sqlite: `x'${vals[i].b}'` }[conn(id).engine]}` : [])).join(' AND '),
    })
  }
  const jump = (r, c) => {
    const f = links.get(shown[c].name)
    if (!f) return
    const my = conn(id).engine === 'mysql'
    const run = follow(r, f.columns, f.ref_columns, { db: (my && f.ref_schema) || table.db, schema: my ? '' : f.ref_schema || table.schema, name: f.ref_table })
    return run && { text: `Ir a su fila en ${f.ref_table}`, run }
  }
  const users = (r) => refs.map((f) => ({ text: label(f.from), hint: refs.filter((x) => x.from === f.from).length > 1 ? f.cols.join(', ') : undefined, run: follow(r, f.refs, f.cols, { db: table.db, schema: f.from.schema, name: f.from.name }) })).filter((x) => x.run)
  const clear = async () => {
    await apply({ filter: '', conds: [] })
    setShowFilter(false)
  }
  const menu = (e, r, c) => {
    const to = jump(r, c), by = users(r)
    openMenu(e, [
    to && { icon: CornerDownRight, text: to.text, hint: 'Ctrl clic', run: to.run },
    by.length > 0 && { icon: Waypoints, text: 'Filas que usan esta', items: by },
    (to || by.length > 0) && '-',
    { icon: Maximize2, text: 'Abrir valor', hint: 'Mayús Intro', run: () => openValue(r, c) },
    { icon: Copy, text: 'Copiar valor', run: async () => { try { await navigator.clipboard.writeText(textOf(await full(r, c))) } catch (e) { toast(e, 'error') } } },
    '-',
    ...quick(c, r < base && !isBlob(orig(r, c)) && !cuts.has(`${r}:${c}`) ? orig(r, c) : undefined),
    editable && '-',
    editable && { icon: CircleSlash, text: 'Poner NULL', hint: 'Ctrl Mayús N', disabled: shown[c].locked, run: () => edit(r, c, null) },
    editable && { icon: Copy, text: 'Duplicar fila', run: () => add(r) },
    editable && { icon: d.gone.has(r) ? Undo2 : Trash2, text: d.gone.has(r) ? 'Recuperar fila' : sel.rows.size > 1 ? `Eliminar ${sel.rows.size} filas` : 'Eliminar fila', danger: !d.gone.has(r), run: remove },
    ])
  }

  useKey((e) => {
    if (!on || S.dialog || S.palette) return
    const mod = e.ctrlKey || e.metaKey
    if (mod && e.key.toLowerCase() === 's') saveNow()
    else if (mod && !e.shiftKey && e.key.toLowerCase() === 'f') search.current.focus()
    else if (e.key === 'F5') refresh(id, reload)
    else return
    e.preventDefault()
  })

  const fresh = () => ({ col: shown[0]?.name ?? '', op: 'eq', value: '' })
  const filters = q.conds.length + (q.filter ? 1 : 0)
  const setCond = (i, p) => setDraft({ ...draft, conds: draft.conds.map((x, j) => (j === i ? { ...x, ...p } : x)) })
  const applyFilter = (e) => { e.preventDefault(); go({ filter: draft.filter, conds: draft.conds, any: draft.any, offset: 0 }, true).then((ok) => ok && setShowFilter(false)) }
  const from = q.offset + 1
  const to = q.offset + base
  return (
    <div class="tabbody" hidden={hidden}>
      <div class="bar">
        <form class="search" onSubmit={(e) => { e.preventDefault(); go({ search: draft.search, offset: 0 }, true) }}>
          <Search size={15} strokeWidth={1.75} />
          <input ref={search} type="search" value={draft.search} placeholder="Buscar en las filas" aria-label="Buscar en las filas" onInput={(e) => { const v = e.currentTarget.value; setDraft({ ...draft, search: v }); if (!v && q.search) go({ search: '', offset: 0 }, true) }} />
        </form>
        <Btn icon={ListFilter} kind={filters ? 'ghost lit' : 'ghost'} aria-expanded={showFilter} onClick={() => { if (!showFilter && !draft.conds.length && !draft.filter) setDraft({ ...draft, conds: [fresh()] }); setShowFilter(!showFilter) }}>Filtrar{filters ? ` (${filters})` : ''}</Btn>
        <Help id="data" />
        <span class="grow" />
        {writable && <><Btn icon={Plus} disabled={busy} onClick={() => add()}>Fila</Btn><IconBtn icon={Trash2} label="Eliminar filas seleccionadas" disabled={!active || busy} onClick={remove} /></>}
        <IconBtn icon={RefreshCw} label="Actualizar (F5)" onClick={() => refresh(id, reload)} />
        <IconBtn icon={Download} label="Exportar tabla" onClick={() => exportData(id, table.db, { only: [table], start: { out: 'csv' }, view: q.filter || q.search || q.conds.length ? { filter: q.filter, search: q.search, conds: q.conds, any: q.any } : undefined })} />
        {writable && <IconBtn icon={Upload} label="Importar CSV" onClick={() => importCsv(id, table)} />}
      </div>
      {!showFilter && filters > 0 && (
        <div class="chips" role="group" aria-label="Filtros activos">
          {q.conds.length > 1 && <Segmented label="Combinar los filtros" value={q.any ? 'any' : 'all'} onChange={(x) => apply({ any: x === 'any' })} items={[['all', 'Todos'], ['any', 'Cualquiera']]} />}
          {q.conds.map((x, i) => <Chip key={i} open={() => setShowFilter(true)} remove={() => apply({ conds: q.conds.filter((_, j) => j !== i) })}>{x.col} <i>{OPS.find(([k]) => k === x.op)[1]}</i>{!x.op.endsWith('null') && <> <b>{x.value === '' ? 'vacío' : x.value}</b></>}</Chip>)}
          {q.filter && <Chip open={() => setShowFilter(true)} remove={() => apply({ filter: '' })}><code>{q.filter}</code></Chip>}
          {filters > 1 && <Btn kind="ghost" onClick={clear}>Quitar todos</Btn>}
        </div>
      )}
      {showFilter && (
        <form class="filters" onSubmit={applyFilter}>
          {draft.conds.map((x, i) => (
            <div key={i}><span class="dim">{i ? (draft.any ? 'o' : 'y') : 'Donde'}</span>
              <Select label="Columna" value={x.col} onChange={(col) => setCond(i, { col })} items={shown.map((c) => [c.name, c.name, { note: c.ty }])} />
              <Select label="Comparación" value={x.op} onChange={(op) => setCond(i, { op })} items={OPS} />
              {!x.op.endsWith('null') && <input aria-label="Valor" placeholder="Valor" value={x.value} spellcheck={false} onInput={(e) => setCond(i, { value: e.currentTarget.value })} />}
              <IconBtn icon={X} label="Quitar condición" onClick={() => setDraft({ ...draft, conds: draft.conds.filter((_, j) => j !== i) })} /></div>
          ))}
          <div class="where"><b>WHERE</b><input value={draft.filter} placeholder="Condición SQL opcional: precio > 100 OR oferta = 1" aria-label="Condición WHERE" spellcheck={false} onInput={(e) => setDraft({ ...draft, filter: e.currentTarget.value })} /></div>
          <div><Btn icon={Plus} kind="ghost" onClick={() => setDraft({ ...draft, conds: [...draft.conds, fresh()] })}>Condición</Btn>
            {draft.conds.length > 1 && <Segmented label="Combinar las condiciones" value={draft.any ? 'any' : 'all'} onChange={(x) => setDraft({ ...draft, any: x === 'any' })} items={[['all', 'Todas'], ['any', 'Cualquiera']]} />}<span class="grow" />
            {filters > 0 && <Btn kind="ghost" onClick={clear}>Quitar filtros</Btn>}
            <Btn type="submit" kind="pri">Aplicar</Btn></div>
        </form>
      )}
      {error && <p class="note err flat" role="alert">{error}</p>}
      {!res && !error ? <Skeleton /> : (
        <div class={`gridwrap ${busy ? 'busy' : ''}`}>
          <Grid name={`g${tab.id}`} cols={shown} count={base + d.added.length} {...{ cell, full, short, dirty, rowState, active, setActive, sel, setSel }} offset={q.offset}
            sort={q.sort && { col: q.sort, desc: q.desc }} onSort={(c) => go(q.sort !== c ? { sort: c, desc: false, offset: 0 } : q.desc ? { sort: null, desc: false, offset: 0 } : { desc: true, offset: 0 }, false)}
            onEdit={editable ? edit : undefined} onPaste={paste} jump={jump} onOpen={openValue} onMenu={menu} onHeadMenu={(e, c) => openMenu(e, quick(c))}
            empty={q.search || filters ? 'Ninguna fila cumple el filtro.' : writable ? 'La tabla está vacía. Añade la primera fila con el botón Fila.' : 'Sin filas.'} />
        </div>
      )}
      <div class="status">
        {n > 0 ? (
          <><span class="pend">{plural(n, 'cambio sin guardar', 'cambios sin guardar')}</span><span class="grow" /><Btn icon={Undo2} onClick={() => setD(none())} disabled={saving}>Descartar</Btn><Btn kind="pri" onClick={save} busy={saving}>Guardar cambios</Btn></>
        ) : (
          <>
            <span>{error ? `${plural(base, 'fila', 'filas')} de antes` : base > 1 ? `${num(from)}–${num(to)}` : num(base && from)}{error ? '' : total != null ? ` de ${plural(total, 'fila', 'filas')}` : counting ? ' filas, contando el total…' : ' filas, total sin contar'}</span>
            {counting && !busy && <Btn kind="ghost" onClick={() => stop('count')}>No contar</Btn>}
            {slow ? <><span class="pend" role="status">Leyendo…</span><Btn onClick={halt}>Detener</Btn></> : res && <span class="dim">{num(res.ms)} ms</span>}
            {info && !writable && <span class="dim" title={locked(id) ?? 'Hace falta una clave primaria o un índice único sin nulos'}>{info.view ? 'Vista de solo lectura' : locked(id) ? 'Solo lectura' : 'Solo lectura: la tabla no tiene clave primaria'}</span>}
            <span class="grow" />
            <IconBtn icon={ChevronFirst} label="Primera página" disabled={!q.offset} onClick={() => go({ offset: 0 }, false)} />
            <IconBtn icon={ChevronLeft} label="Página anterior" disabled={!q.offset} onClick={() => go({ offset: Math.max(0, q.offset - S.prefs.page) }, false)} />
            <IconBtn icon={ChevronRight} label="Página siguiente" disabled={base < page.current || (total != null && to >= total)} onClick={() => go({ offset: q.offset + base }, false)} />
            <IconBtn icon={ChevronLast} label={total == null ? 'Última página (hace falta el total)' : 'Última página'} disabled={total == null || to >= total} onClick={() => go({ offset: Math.floor((total - 1) / S.prefs.page) * S.prefs.page }, false)} />
          </>
        )}
      </div>
    </div>
  )
}

export const Skeleton = () => <div class="skel big" aria-label="Cargando">{[...Array(9)].map((_, i) => <i key={i} />)}</div>

function Shape({ id, table, info, reload, again, part, setPart }) {
  const engine = conn(id).engine
  const { db } = table
  // Lo que se perdería de Datos se dice en la misma confirmación, no en otra antes
  const run = async (ch, o) => {
    const n = pending.get(S.active)
    const lose = n > 0 && `Además se descarta lo que no has guardado en Datos: ${plural(n, 'cambio', 'cambios')}.`
    if (await change(id, db, { table, ...ch }, { ...o, note: [o.note, lose].filter(Boolean).join(' ') })) { keepTab(); reload() }
  }
  const names = info.columns.map((c) => c.name)
  const editCol = async (old) => {
    const c = await ask('column', { id, table, column: old })
    if (!c) return
    if (old) run({ op: 'change_column', old, new: c }, { title: `Cambiar ${old.name}`, action: 'Aplicar' })
    else run(addColumn(c), { title: `Añadir ${c.name}`, action: 'Añadir columna' })
  }
  const editIndex = async (old) => {
    if (old?.locked) return toast(old.locked)
    const i = await ask('index', { table: table.name, columns: names, old })
    if (!i) return
    if (old) run({ op: 'edit_index', old: old.name, ...i }, { title: `Cambiar ${old.name}`, action: 'Cambiar índice', note: 'El índice se rehace: en una tabla grande puede tardar.' })
    else run({ op: 'add_index', ...i }, { title: 'Crear índice', action: 'Crear índice' })
  }
  const editFk = async (old, from = names[0]) => {
    let tables
    try { tables = await call('diagram', { id, db }) } catch (e) { return toast(e, 'error') }
    const f = await ask('fk', { id, table, tables, from, old })
    if (!f) return
    const { columns, ref_schema, ref_table, ref_columns, on_delete } = f
    if (old) run({ op: 'edit_fk', old, columns, ref_schema, ref_table, ref_columns, on_delete }, { title: `Cambiar ${old.name}`, action: 'Cambiar clave',
      note: engine === 'mysql' && 'MySQL no deja quitar y crear una clave con el mismo nombre a la vez: por eso aparece otro nombre en el SQL. Si algo falla, la tabla no se queda sin clave.' })
    else run({ op: 'add_fk', ...f }, { title: 'Crear clave foránea', action: 'Crear clave' })
  }
  const togglePk = (c) => {
    const now = info.columns.filter((x) => x.pk).map((x) => x.name)
    run({ op: 'set_pk', columns: c.pk ? now.filter((n) => n !== c.name) : [...now, c.name], old: now.length ? (info.indexes.find((x) => x.primary)?.name ?? 'PRIMARY') : null }, { title: `Clave primaria de ${table.name}`, action: 'Cambiar clave' })
  }
  const linked = (c) => info.fks.find((f) => f.columns.includes(c.name))
  const rw = !info.view && !locked(id)
  const at = info.view ? 'cols' : part
  return (
    <>
      <div class="bar">
        {!info.view && <Segmented label="Parte de la estructura" value={at} onChange={setPart} items={[['cols', `Columnas ${info.columns.length}`], ['indexes', `Índices ${info.indexes.length}`], ['fks', `Claves foráneas ${info.fks.length}`]]} />}
        {!info.view && <Help id={at} />}
        <span class="grow" />
        {rw && at === 'cols' && <Btn icon={Plus} onClick={() => editCol()}>Columna</Btn>}
        {rw && at === 'indexes' && <Btn icon={Plus} onClick={() => editIndex()}>Índice</Btn>}
        {rw && at === 'fks' && <Btn icon={Plus} onClick={() => editFk()}>Clave</Btn>}
        <IconBtn icon={RefreshCw} label="Actualizar" onClick={() => refresh(id, again)} />
      </div>
      <div class="pane">
        {at === 'cols' && (
          <table class="plain">
            <thead><tr><th>Nombre</th><th>Tipo</th><th>Nulo</th><th>Por defecto</th><th>Notas</th><th /></tr></thead>
            <tbody>{info.columns.map((c) => (
              <tr key={c.name} onDblClick={() => rw && editCol(c)}>
                <td><b>{c.name}</b><IconBtn icon={KeyRound} size={13} class={`ib key ${c.pk ? 'pk' : ''}`} aria-pressed={c.pk} label={c.pk ? 'Quitar de la clave primaria' : 'Añadir a la clave primaria'} disabled={!rw} onClick={() => togglePk(c)} />
                  {(rw || linked(c)) && <IconBtn icon={Link2} size={13} class={`ib key ${linked(c) ? 'pk' : ''}`} aria-pressed={!!linked(c)} label={linked(c) ? `Clave foránea a ${linked(c).ref_table}` : 'Convertir en clave foránea'} disabled={!rw} onClick={() => editFk(linked(c), c.name)} />}</td>
                <td class="mono">{c.ty || 'sin tipo'}</td><td>{c.nullable ? 'Sí' : 'No'}</td><td class="mono">{c.generated ? '' : c.default}</td>
                <td class="dim">{[c.auto && 'autoincremental', c.generated && 'generada', c.on_update && `on update ${c.on_update}`, c.comment].filter(Boolean).join(', ')}</td>
                <td class="ops">{rw && <>{isAuto(c) && <IconBtn icon={RotateCcw} label={`Reiniciar el autoincremental de ${c.name}`} onClick={() => resetAuto(id, table, c.name)} />}<IconBtn icon={Pencil} label={`Editar ${c.name}`} onClick={() => editCol(c)} /><IconBtn icon={Trash2} label={`Eliminar ${c.name}`} onClick={() => run({ op: 'drop_column', name: c.name }, { title: `Eliminar ${c.name}`, action: 'Eliminar columna', danger: true })} /></>}</td>
              </tr>
            ))}</tbody>
          </table>
        )}
        {at === 'indexes' && (info.indexes.length ? <table class="plain"><thead><tr><th>Nombre</th><th>Columnas</th><th>Tipo</th><th /></tr></thead><tbody>{info.indexes.map((i) => (
          <tr key={i.name} onDblClick={() => rw && editIndex(i)}><td><b>{i.name}</b></td><td>{(i.parts.length ? i.parts.map(unquoted) : i.columns).join(', ')}</td><td class="dim">{i.primary ? 'Primario' : i.unique ? 'Único' : 'Normal'}</td>
            <td class="ops">{rw && <><IconBtn icon={Pencil} label={`Editar ${i.name}`} title={i.locked || `Editar ${i.name}`} aria-disabled={!!i.locked} onClick={() => editIndex(i)} />
              {!(engine === 'sqlite' && i.constraint) && <IconBtn icon={Trash2} label={`Eliminar ${i.name}`} onClick={() => run({ op: 'drop_index', name: i.name, constraint: i.constraint, primary: i.primary }, { title: `Eliminar ${i.name}`, action: 'Eliminar índice', danger: true })} />}</>}</td></tr>
        ))}</tbody></table> : <p class="dim">Sin índices. Añade uno en las columnas por las que filtras a menudo.</p>)}
        {at === 'fks' && (info.fks.length ? <table class="plain"><thead><tr><th>Nombre</th><th>Columnas</th><th>Apunta a</th><th>Al borrar</th><th /></tr></thead><tbody>{info.fks.map((f) => (
          <tr key={f.name} onDblClick={() => rw && editFk(f)}><td><b>{f.name}</b></td><td>{f.columns.join(', ')}</td><td>{f.ref_table} ({f.ref_columns.join(', ')})</td><td class="dim">{f.on_delete}</td>
            <td class="ops">{rw && <><IconBtn icon={Pencil} label={`Editar ${f.name}`} onClick={() => editFk(f)} /><IconBtn icon={Trash2} label={`Eliminar ${f.name}`} onClick={() => run({ op: 'drop_fk', name: f.name, columns: f.columns }, { title: `Eliminar ${f.name}`, action: 'Eliminar clave', danger: true })} /></>}</td></tr>
        ))}</tbody></table> : <p class="dim">Esta tabla no apunta a ninguna otra.</p>)}
      </div>
    </>
  )
}
