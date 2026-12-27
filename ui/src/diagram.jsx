import './diagram.css'
import { Component } from 'preact'
import { useEffect, useMemo, useRef, useState } from 'preact/hooks'
import { Ellipsis, KeyRound, LayoutGrid, Link2, Maximize, Minus, Pencil, Plus, RefreshCw, Search, Table2, TextCursorInput, Trash2, Undo2, Unlink, X } from 'lucide-preact'
import { S, addColumn, ask, call, change, conn, label, locked, openMenu, openTable, persist, refresh, toast } from './store.js'
import { newTable, tableMenu, writes } from './sidebar.jsx'
import { Btn, Check, Help, IconBtn, useKey } from './ui.jsx'
import { Skeleton } from './table.jsx'
import { plural } from './values.js'

const W = 250, HEAD = 38, ROW = 28, PAD = 6, LOW = 0.08
/** En bases con más campos que MANY, por debajo del zoom FAR (no se leen) las tarjetas se dibujan sin ellos. */
const FAR = 0.5, MANY = 800
const keyOf = (t) => `${t.schema}.${t.name}`
const isFk = (t, c) => t.fks.some((f) => f.columns.includes(c))
const rowsOf = (t, keys) => (keys ? t.columns.filter((c) => c.pk || isFk(t, c.name)) : t.columns)
const brief = (ty) => ty?.replace('character varying', 'varchar').replace(/^(time(?:stamp)?)(.*) with time zone/, '$1tz$2').replace(' without time zone', '')
const tidy = (n) => Math.round(n / 10) * 10
const read = (k) => { try { return JSON.parse(localStorage.getItem(k)) } catch { return null } }

/** Padres a la izquierda e hijas a la derecha; las tablas sueltas, debajo. */
function arrange(tables, links, height) {
  const level = new Map()
  const depth = (k, seen) => {
    if (level.has(k)) return level.get(k)
    if (seen.has(k)) return 0
    const up = links.filter((l) => l.from === k && l.to !== k).map((l) => depth(l.to, new Set([...seen, k])) + 1)
    const d = Math.max(0, ...up)
    level.set(k, d)
    return d
  }
  const tied = new Set(links.filter((l) => l.from !== l.to).flatMap((l) => [l.from, l.to]))
  const cols = []
  for (const t of tables) if (tied.has(keyOf(t))) (cols[depth(keyOf(t), new Set())] ??= []).push(t)
  const pos = {}
  // Columnas tan altas como haga falta para que el conjunto quepa bien en una pantalla apaisada
  const tallest = Math.max(900, Math.sqrt(tables.reduce((n, t) => n + (W + 60) * (height(t) + 40), 0) / 1.5))
  let bottom = 0
  let x = 0
  for (const list of cols.filter(Boolean)) {
    // Cerca de sus padres, para cruzar menos líneas
    const mean = (t) => { const ys = links.filter((l) => l.from === keyOf(t) && pos[l.to]).map((l) => pos[l.to].y); return ys.length ? ys.reduce((a, b) => a + b, 0) / ys.length : 0 }
    list.sort((a, b) => mean(a) - mean(b))
    let y = 0
    for (const t of list) {
      const h = height(t)
      if (y && y + h > tallest) { y = 0; x += W + 60 }
      pos[keyOf(t)] = { x, y }
      y += h + 40
      bottom = Math.max(bottom, y)
    }
    x += W + 130
  }
  let cx = 0, cy = bottom && bottom + 20, tall = 0
  const wide = Math.max(4 * (W + 40), x - 130)
  for (const t of tables.filter((t) => !tied.has(keyOf(t)))) {
    if (cx + W > wide) { cx = 0; cy += tall + 40; tall = 0 }
    pos[keyOf(t)] = { x: cx, y: cy }
    cx += W + 40
    tall = Math.max(tall, height(t))
  }
  return pos
}

/** Tarjeta de una tabla. Solo se vuelve a dibujar si cambia algo suyo: con muchas tablas, mover una no toca las demás. */
class Card extends Component {
  shouldComponentUpdate(n) { return Object.keys(n).some((k) => n[k] !== this.props[k]) }
  render({ t, x, y, keys, on, drop, dropCol, faded, far, act }) {
    const a = act.current
    return (
      <section data-t={keyOf(t)} class={`uml ${on ? 'on' : ''} ${drop ? 'drop' : ''} ${faded ? 'faded' : ''} ${far ? 'far' : ''}`} style={{ left: `${x}px`, top: `${y}px`, width: `${W}px` }} aria-label={`Tabla ${label(t)}`}>
        <header tabIndex={0} title="Arrastra para mover. Doble clic para ver los datos." onPointerDown={(e) => a.drag(e, t)} onKeyDown={(e) => e.target === e.currentTarget && a.nudge(e, t)} onFocus={() => a.select(t)} onDblClick={(e) => { if (!e.target.closest('.ib')) a.open(t) }} onContextMenu={(e) => openMenu(e, a.cardMenu(t))}>
          <Table2 size={14} strokeWidth={1.75} /><b>{label(t)}</b>
          {!far && <>{a.add && <IconBtn icon={Plus} size={14} label={`Añadir campo a ${t.name}`} onClick={() => a.editCol(t)} />}<IconBtn icon={Ellipsis} size={14} label={`Opciones de ${t.name}`} onClick={(e) => openMenu(e, a.cardMenu(t))} /></>}
        </header>
        {far ? <div class="bars" style={{ height: `${rowsOf(t, keys).length * ROW}px` }} /> : rowsOf(t, keys).map((c) => (
          <div key={c.name} data-c={c.name} class={`attr ${dropCol === c.name ? 'drop' : ''}`} onContextMenu={(e) => openMenu(e, a.colMenu(t, c))}>
            <button type="button" class="field-row" title={`${c.name}: ${c.ty || 'sin tipo'}${c.nullable ? '' : ', obligatorio'}${c.comment ? `. ${c.comment}` : ''}. Doble clic para editar.`} onDblClick={() => a.editCol(t, c)} onKeyDown={(e) => { if (e.key === 'Enter') { e.preventDefault(); a.editCol(t, c) } }}>
              <span class="mark">{c.pk ? <KeyRound size={12} aria-label="Clave primaria" /> : isFk(t, c.name) ? <Link2 size={12} aria-label="Clave foránea" /> : null}</span>
              <span class="an">{c.name}{!c.nullable && <i title="Obligatorio">*</i>}</span><span class="at">{brief(c.ty)}</span>
            </button>
            {a.add && <IconBtn icon={Ellipsis} size={14} tabIndex={-1} label={`Opciones de ${t.name}.${c.name}`} onClick={(e) => openMenu(e, a.colMenu(t, c))} />}
            <span class="port" title="Arrastra hasta otra tabla para relacionarlas" onPointerDown={(e) => a.pull(e, t, c)} />
          </div>
        ))}
      </section>
    )
  }
}

export function DiagramTab({ tab, on }) {
  const { conn: id, db } = tab
  const engine = conn(id).engine
  const memory = `diagram:${id}:${db}`
  const [tables, setTables] = useState(null)
  const [error, setError] = useState(null)
  const [pos, setPos] = useState(() => read(memory) ?? {})
  const [keys, setKeys] = useState(false)
  const [sel, setSel] = useState(null) // { t } | { t, c } | { link }
  const [wire, setWire] = useState(null) // relación que se está trazando
  const [hint, setHint] = useState(() => !localStorage.getItem('diagram-hint'))
  const [zoom, setZoom] = useState(1)
  const [win, setWin] = useState({ far: true }) // trozo del plano que se dibuja; de lejos, todo
  const [q, setQ] = useState('')
  const [before, setBefore] = useState(null) // posiciones anteriores a "Ordenar"
  const turn = useRef(-1) // coincidencia de la búsqueda en la que se está
  const find = useRef()
  const box = useRef()
  const plane = useRef()
  const view = useRef({ x: 40, y: 40, k: 1 })
  const fresh = useRef(null) // dónde colocar la tabla que se acaba de crear
  const fitted = useRef(false)

  const paint = (glide) => {
    box.current.classList.toggle('glide', !!glide)
    const v = view.current
    plane.current.style.transform = `translate(${v.x}px, ${v.y}px) scale(${v.k})`
    box.current.style.backgroundPosition = `${v.x}px ${v.y}px`
    const dot = 20 * v.k * (v.k < 0.25 ? 8 : v.k < 0.6 ? 3 : 1)
    box.current.style.backgroundSize = `${dot}px ${dot}px`
    setZoom(v.k)
    look()
  }
  /** Solo se dibuja lo que se ve y un margen alrededor: con cientos de tablas, tenerlas todas traba cada movimiento. */
  const look = () => {
    const r = box.current?.getBoundingClientRect()
    if (!r?.width) return
    const v = view.current, w = r.width / v.k, h = r.height / v.k, x = -v.x / v.k, y = -v.y / v.k
    const many = (tables ?? []).reduce((n, t) => n + t.columns.length, 0) > MANY
    setWin((o) => {
      if (many && v.k < FAR) return o.far ? o : { far: true }
      if (!o.far && x >= o.x0 && y >= o.y0 && x + w <= o.x1 && y + h <= o.y1 && o.x1 - o.x0 < 4 * w) return o
      return { x0: x - w / 4, y0: y - h / 4, x1: x + w * 1.25, y1: y + h * 1.25 }
    })
  }
  const inView = (x0, y0, x1, y1) => win.far || (x1 > win.x0 && x0 < win.x1 && y1 > win.y0 && y0 < win.y1)
  const load = async () => {
    try { setTables(await call('diagram', { id, db })); setError(null) } catch (e) { setError(String(e)) }
  }
  useEffect(() => {
    load()
    const f = (e) => e.detail.id === id && e.detail.db === db && load()
    addEventListener('schema-changed', f)
    return () => removeEventListener('schema-changed', f)
  }, [])

  const links = useMemo(() => {
    const has = new Set((tables ?? []).map(keyOf))
    return (tables ?? []).flatMap((t) => t.fks.map((f) => ({ id: `${keyOf(t)}|${f.name}`, from: keyOf(t), to: `${f.ref_schema || t.schema}.${f.ref_table}`, f, t }))).filter((l) => has.has(l.to))
  }, [tables])
  const rows = (t) => rowsOf(t, keys)
  const height = (t) => HEAD + rows(t).length * ROW + PAD

  // Las tablas sin sitio guardado se colocan; las demás se quedan donde se dejaron
  useEffect(() => {
    if (!tables) return
    const next = Object.fromEntries(tables.filter((t) => pos[keyOf(t)]).map((t) => [keyOf(t), pos[keyOf(t)]]))
    const lost = tables.filter((t) => !next[keyOf(t)]), gone = Object.keys(pos).filter((k) => !next[k])
    const known = tables.length - lost.length, at = fresh.current
    if (lost.length) {
      const auto = arrange(tables, links, height)
      const below = Math.max(0, ...tables.filter((t) => next[keyOf(t)]).map((t) => next[keyOf(t)].y + height(t) + 40))
      // Una sale y otra entra: se le ha cambiado el nombre
      const renamed = lost.length === 1 && gone.length === 1 && !at
      lost.forEach((t, i) => { next[keyOf(t)] = at && i === 0 ? at : renamed ? pos[gone[0]] : !known ? auto[keyOf(t)] : { x: i * (W + 40), y: below } })
      if (at) { setSel({ t: keyOf(lost[0]) }); fitted.current = true }
      fresh.current = null
    }
    if (lost.length || gone.length) place(next)
    if (!fitted.current) setTimeout(() => fit(next), 0)
  }, [tables])
  const place = (p) => { setPos(p); setBefore(null); persist(memory, p) }

  const fit = (p = pos, glide) => {
    const list = (tables ?? []).filter((t) => p[keyOf(t)])
    const r = box.current?.getBoundingClientRect()
    if (!list.length || !r?.width) return
    fitted.current = true
    const x0 = Math.min(...list.map((t) => p[keyOf(t)].x)), y0 = Math.min(...list.map((t) => p[keyOf(t)].y))
    const x1 = Math.max(...list.map((t) => p[keyOf(t)].x + W)), y1 = Math.max(...list.map((t) => p[keyOf(t)].y + height(t)))
    const k = Math.max(LOW, Math.min(1, (r.width - 80) / (x1 - x0), (r.height - 80) / (y1 - y0)))
    view.current = { k, x: (r.width - (x1 - x0) * k) / 2 - x0 * k, y: Math.max(40, (r.height - (y1 - y0) * k) / 2) - y0 * k }
    paint(glide)
  }
  const goTo = (t) => {
    const r = box.current.getBoundingClientRect(), p = pos[keyOf(t)], h = height(t)
    view.current = { k: 1, x: r.width / 2 - p.x - W / 2, y: h > r.height - 80 ? 40 - p.y : r.height / 2 - p.y - h / 2 }
    setSel({ t: keyOf(t) })
    paint(true)
  }
  const hits = q.trim() ? (tables ?? []).filter((t) => label(t).toLowerCase().includes(q.trim().toLowerCase())) : []
  const search = (e) => {
    if (e.key === 'Escape') { setQ(''); box.current.focus() } else if (e.key === 'Enter' && hits.length) goTo(hits[(turn.current = (turn.current + (e.shiftKey ? hits.length - 1 : 1)) % hits.length)])
    else return
    e.preventDefault()
    e.stopPropagation()
  }
  const sort = () => { const old = pos, p = arrange(tables, links, height); place(p); setBefore(old); setTimeout(() => fit(p, true), 0) }
  useEffect(() => { if (on && tables && !fitted.current) fit() }, [on])

  const scale = (f, x, y, glide = x === undefined) => {
    const v = view.current
    const r = box.current.getBoundingClientRect()
    x ??= r.width / 2
    y ??= r.height / 2
    const k = Math.max(LOW, Math.min(2, v.k * f))
    view.current = { k, x: x - ((x - v.x) * k) / v.k, y: y - ((y - v.y) * k) / v.k }
    paint(glide)
  }
  useEffect(() => {
    const el = box.current
    if (!el) return
    const wheel = (e) => { e.preventDefault(); const r = el.getBoundingClientRect(); scale(Math.exp(-e.deltaY * 0.0015), e.clientX - r.left, e.clientY - r.top) }
    el.addEventListener('wheel', wheel, { passive: false })
    const size = new ResizeObserver(look)
    size.observe(el)
    return () => { el.removeEventListener('wheel', wheel); size.disconnect() }
  }, [tables])
  const world = (e) => { const r = box.current.getBoundingClientRect(), v = view.current; return { x: (e.clientX - r.left - v.x) / v.k, y: (e.clientY - r.top - v.y) / v.k } }

  const track = (move, up) => {
    const end = (e) => { removeEventListener('pointermove', move); removeEventListener('pointerup', end); removeEventListener('pointercancel', end); up?.(e) }
    addEventListener('pointermove', move)
    addEventListener('pointerup', end)
    addEventListener('pointercancel', end)
  }
  const pan = (e) => {
    if (e.button > 1 || e.target.closest('.uml, .umlbar, .hintbar')) return
    setSel(null)
    const { clientX: x, clientY: y } = e, v = { ...view.current }
    box.current.classList.add('panning')
    track((m) => { view.current = { ...v, x: v.x + m.clientX - x, y: v.y + m.clientY - y }; paint() }, () => box.current?.classList.remove('panning'))
  }
  const drag = (e, t) => {
    if (e.button || e.target.closest('.ib')) return
    const k = keyOf(t), from = pos[k], start = world(e)
    let now = pos
    setSel({ t: k })
    track((m) => {
      const w = world(m)
      now = { ...pos, [k]: { x: tidy(from.x + w.x - start.x), y: tidy(from.y + w.y - start.y) } }
      setPos(now)
    }, () => now !== pos && place(now))
  }
  const nudge = (e, t) => {
    const d = { ArrowLeft: [-20, 0], ArrowRight: [20, 0], ArrowUp: [0, -20], ArrowDown: [0, 20] }[e.key]
    if (!d) return
    e.preventDefault()
    const p = pos[keyOf(t)]
    place({ ...pos, [keyOf(t)]: { x: p.x + d[0], y: p.y + d[1] } })
  }

  // ---- cambios
  const ref = (t) => ({ db, schema: t.schema, name: t.name })
  const run = (t, ch, o) => change(id, db, { table: ref(t), ...ch }, o)
  const editCol = async (t, old) => {
    if (locked(id)) return toast(`${locked(id)} y no admite cambios.`)
    const c = await ask('column', { id, table: ref(t), column: old })
    if (!c) return
    if (old) run(t, { op: 'change_column', old, new: c }, { title: `Cambiar ${t.name}.${old.name}`, action: 'Aplicar' })
    else run(t, addColumn(c), { title: `Añadir ${c.name} a ${t.name}`, action: 'Añadir campo' })
  }
  const relate = async (t, from, to, toCol) => {
    if (locked(id)) return toast(`${locked(id)} y no admite cambios.`)
    const f = await ask('fk', { id, table: ref(t), tables, from, to: to && keyOf(to), toCol })
    if (f) run(t, { op: 'add_fk', ...f }, { title: `Relacionar ${t.name} con ${f.ref_table}`, action: 'Crear relación' })
  }
  const unlink = (l) => run(l.t, { op: 'drop_fk', name: l.f.name, columns: l.f.columns }, { title: `Quitar la relación con ${l.f.ref_table}`, action: 'Quitar relación' })
  const togglePk = async (t, c) => {
    try {
      const i = await call('table_info', { id, table: ref(t) })
      const now = i.columns.filter((x) => x.pk).map((x) => x.name)
      const next = c.pk ? now.filter((n) => n !== c.name) : [...now, c.name]
      run(t, { op: 'set_pk', columns: next, old: now.length ? (i.indexes.find((x) => x.primary)?.name ?? 'PRIMARY') : null }, { title: `Clave primaria de ${t.name}`, action: 'Cambiar clave' })
    } catch (e) { toast(e, 'error') }
  }
  /** El hueco libre más cercano al centro de lo que se ve. */
  const spot = () => {
    const r = box.current.getBoundingClientRect(), c = world({ clientX: r.left + r.width / 2, clientY: r.top + r.height / 2 }), H = 180
    const free = (x, y) => tables.every((t) => { const p = pos[keyOf(t)]; return !p || x + W + 20 < p.x || p.x + W + 20 < x || y + H + 20 < p.y || p.y + height(t) + 20 < y })
    for (let d = 0; d < 6000; d += 40) for (let g = 0; g < 16; g++) {
      const x = tidy(c.x - W / 2 + d * Math.cos((g * Math.PI) / 8)), y = tidy(c.y - H / 2 + d * Math.sin((g * Math.PI) / 8))
      if (free(x, y)) return { x, y }
    }
  }
  const create = async (at) => {
    fresh.current = at ? { x: tidy(at.x), y: tidy(at.y) } : tables.length ? spot() : null
    if (!(await newTable(id, db, false))) fresh.current = null
  }
  const colMenu = (t, c) => [
    { icon: Pencil, text: 'Editar campo…', run: () => editCol(t, c) },
    { icon: KeyRound, text: c.pk ? 'Quitar de la clave primaria…' : 'Añadir a la clave primaria…', run: () => togglePk(t, c) },
    { icon: Link2, text: 'Relacionar con otra tabla…', run: () => relate(t, c.name) },
    ...links.filter((l) => l.from === keyOf(t) && l.f.columns.includes(c.name)).map((l) => ({ icon: Unlink, text: `Quitar relación con ${l.f.ref_table}…`, danger: true, run: () => unlink(l) })),
    '-',
    { icon: Trash2, text: 'Eliminar campo…', danger: true, run: () => run(t, { op: 'drop_column', name: c.name }, { title: `Eliminar ${t.name}.${c.name}`, action: 'Eliminar campo', danger: true }) },
  ].map((m) => (m === '-' ? m : writes(id, m)))
  const cardMenu = (t) => [
    writes(id, { icon: Plus, text: 'Añadir campo…', run: () => editCol(t) }),
    writes(id, { icon: Link2, text: 'Relacionar con otra tabla…', run: () => relate(t) }),
    '-',
    ...tableMenu(id, db, { ...t, view: false }),
  ]
  /** Se tira de un campo hasta otra tabla. */
  const pull = (e, t, c) => {
    if (e.button) return
    e.preventDefault()
    e.stopPropagation()
    const over = (m) => {
      const el = document.elementFromPoint(m.clientX, m.clientY)?.closest('.uml')
      return el && { t: tables.find((x) => keyOf(x) === el.dataset.t), c: document.elementFromPoint(m.clientX, m.clientY).closest('[data-c]')?.dataset.c }
    }
    const draw = (m) => { const o = over(m); setWire({ t: keyOf(t), name: t.name, c: c.name, at: world(m), over: o && keyOf(o.t), to: o?.t.name, overCol: o?.c }) }
    draw(e)
    track(draw, (m) => {
      setWire(null)
      if (m.type !== 'pointerup') return
      if (Math.hypot(m.clientX - e.clientX, m.clientY - e.clientY) < 5) return void relate(t, c.name) // solo un clic
      const o = over(m)
      if (o && !(o.t === t && (!o.c || o.c === c.name))) relate(t, c.name, o.t, o.t.columns.find((x) => x.name === o.c)?.pk ? o.c : undefined)
    })
  }

  useKey((e) => {
    if (!on || S.dialog || S.palette || e.target.closest?.('input, textarea, select')) return
    if (e.key === 'F5') refresh(id, load)
    else if (e.ctrlKey && e.key === 'f') find.current?.focus()
    else if (e.ctrlKey || e.altKey) return
    else if (e.key === '+') scale(1.2)
    else if (e.key === '-') scale(1 / 1.2)
    else if (e.key === '0') fit(pos, true)
    else if (e.key === 'Escape') setSel(null)
    else if (e.key === 'Delete' && sel?.link) { const l = links.find((x) => x.id === sel.link); l && unlink(l) }
    else return
    e.preventDefault()
  })

  const rowY = (t, c) => { const i = rows(t).findIndex((x) => x.name === c); return pos[keyOf(t)].y + (i < 0 ? HEAD / 2 : HEAD + i * ROW + ROW / 2) }
  const curve = (a, da, b, dbx) => { const k = Math.max(46, Math.abs(a.x - b.x) / 2); return `M${a.x} ${a.y}C${a.x + da * k} ${a.y} ${b.x + dbx * k} ${b.y} ${b.x} ${b.y}` }
  const drawn = useMemo(() => {
    const byKey = new Map((tables ?? []).map((t) => [keyOf(t), t]))
    const drawn = links.map((l) => {
      const child = l.t, parent = byKey.get(l.to)
      const p = pos[l.from], q = pos[l.to]
      if (!p || !q) return null
      const [ds, de] = p.x >= q.x + W + 30 ? [-1, 1] : q.x >= p.x + W + 30 ? [1, -1] : [1, 1]
      const a = { x: ds < 0 ? p.x : p.x + W, y: rowY(child, l.f.columns[0]) }, b = { x: de < 0 ? q.x : q.x + W, y: rowY(parent, l.f.ref_columns[0]) }
      const cols = l.f.columns.map((n) => child.columns.find((c) => c.name === n))
      const pk = child.columns.filter((c) => c.pk)
      const one = pk.length === cols.length && cols.every((c) => c?.pk)
      return { ...l, a, b, ds, de, d: curve(a, ds, b, de), many: one ? '0..1' : '0..*', need: cols.some((c) => c?.nullable) ? '0..1' : '1' }
    }).filter(Boolean)
    // Varias relaciones llegan al mismo punto: la segunda etiqueta va debajo y las demás no se escriben
    const seen = {}
    for (const l of drawn) { const at = (seen[`${l.b.x},${l.b.y},${l.de}`] ??= []); if (!at.includes(l.need)) l.dy = [-6, 15][at.push(l.need) - 1] }
    return drawn
  }, [links, pos, keys])
  const lit = sel?.link ?? null
  const near = sel?.t ? new Set(links.filter((l) => l.from === sel.t || l.to === sel.t).map((l) => l.id)) : null

  const act = useRef()
  act.current = { add: !conn(id).isar, drag, nudge, pull, editCol, cardMenu, colMenu, select: (t) => setSel({ t: keyOf(t) }), open: (t) => openTable(id, db, { ...t, view: false }) }

  if (error) return <div class="fail"><h2>No se pudo leer la base de datos</h2><p>{error}</p><Btn icon={RefreshCw} onClick={load}>Reintentar</Btn></div>
  const chosen = drawn.find((l) => l.id === lit)
  return (
    <div class="tabbody">
      <div class="bar">
        {!conn(id).isar && <Btn icon={Plus} kind="pri" disabled={!tables || !!locked(id)} title={locked(id)} onClick={() => create()}>Nueva tabla</Btn>}
        {tables?.length > 1 && <div class="search"><Search size={15} strokeWidth={1.75} /><input ref={find} type="search" placeholder="Buscar tabla" aria-label="Buscar tabla" title="Intro va a la siguiente coincidencia (Ctrl + F)" value={q} spellcheck={false} onInput={(e) => { setQ(e.currentTarget.value); turn.current = -1 }} onKeyDown={search} /></div>}
        {q.trim() && <span class="dim" role="status">{hits.length ? `${plural(hits.length, 'tabla', 'tablas')}, Intro para ir` : 'Ninguna coincide'}</span>}
        <Check checked={keys} onChange={setKeys}>Solo claves</Check>
        <Help id="diagram" />
        <span class="grow" />
        <Btn icon={LayoutGrid} kind="ghost" onClick={sort} disabled={!tables?.length}>Ordenar</Btn>
        <IconBtn icon={RefreshCw} label="Actualizar (F5)" onClick={() => refresh(id, load)} />
      </div>
      {!tables ? <Skeleton /> : (
        <div class={`canvas ${wire ? 'wiring' : ''}`} ref={box} tabIndex={-1} onPointerDown={pan} onDblClick={(e) => { if (!e.target.closest('.uml, .umlbar, .hintbar, .edge')) create(world(e)) }}>
          <div class="plane" ref={plane}>
            <svg class="edges" width="1" height="1" aria-hidden="true">
              <defs><marker id={`tip${tab.id}`} viewBox="0 0 10 10" refX="9" refY="5" markerWidth="8" markerHeight="8" orient="auto-start-reverse"><path d="M1 1 9 5 1 9" fill="none" stroke="context-stroke" stroke-width="1.6" /></marker></defs>
              {drawn.filter((l) => { const k = Math.max(46, Math.abs(l.a.x - l.b.x) / 2); return inView(Math.min(l.a.x, l.b.x) - k, Math.min(l.a.y, l.b.y) - 20, Math.max(l.a.x, l.b.x) + k, Math.max(l.a.y, l.b.y) + 20) }).map((l) => (
                <g key={l.id} class={`edge ${l.id === lit || near?.has(l.id) ? 'on' : ''}`} onPointerDown={(e) => { e.stopPropagation(); setSel({ link: l.id }) }} onDblClick={(e) => e.stopPropagation()} onContextMenu={(e) => { setSel({ link: l.id }); openMenu(e, [writes(id, { icon: Unlink, text: 'Quitar relación…', danger: true, run: () => unlink(l) })]) }}>
                  <path class="hit" d={l.d} /><path class="line" d={l.d} marker-end={win.far ? undefined : `url(#tip${tab.id})`} />
                  {!win.far && <><text x={l.a.x + l.ds * 8} y={l.a.y - 6} text-anchor={l.ds < 0 ? 'end' : 'start'}>{l.many}</text>{l.dy && <text x={l.b.x + l.de * 12} y={l.b.y + l.dy} text-anchor={l.de < 0 ? 'end' : 'start'}>{l.need}</text>}</>}
                </g>
              ))}
              {wire && pos[wire.t] && (() => { const t = tables.find((x) => keyOf(x) === wire.t), right = wire.at.x > pos[wire.t].x + W / 2; return <path class="line wire" d={curve({ x: pos[wire.t].x + (right ? W : 0), y: rowY(t, wire.c) }, right ? 1 : -1, wire.at, right ? -1 : 1)} /> })()}
            </svg>
            {tables.map((t) => { const k = keyOf(t), p = pos[k]; return p && (sel?.t === k || inView(p.x, p.y, p.x + W, p.y + height(t))) && <Card key={k} far={!!win.far} t={t} x={p.x} y={p.y} keys={keys} on={sel?.t === k} drop={wire?.over === k} dropCol={wire?.over === k ? wire.overCol : undefined} faded={!!q.trim() && !hits.includes(t)} act={act} /> })}
          </div>
          {!tables.length && <div class="idle over"><p>Esta base de datos no tiene tablas.</p><p class="dim">Haz doble clic aquí para crear la primera.</p></div>}
          <div class="umlbar"><IconBtn icon={Minus} label="Alejar" onClick={() => scale(1 / 1.2)} /><button type="button" title="Tamaño real" onClick={() => scale(1 / view.current.k)}>{Math.round(zoom * 100)} %</button><IconBtn icon={Plus} label="Acercar" onClick={() => scale(1.2)} /><IconBtn icon={Maximize} label="Ver todo" onClick={() => fit(pos, true)} /></div>
          {wire ? <div class="hintbar"><Link2 size={15} /><span>{wire.to ? <><b>{wire.name}.{wire.c}</b> apuntará a <b>{wire.to}</b></> : <>Suelta sobre la tabla a la que apunta <b>{wire.name}.{wire.c}</b></>}</span></div>
            : before ? <div class="hintbar"><LayoutGrid size={15} /><span>Tablas ordenadas.</span><Btn icon={Undo2} onClick={() => { place(before); fit(before, true) }}>Deshacer</Btn><IconBtn icon={X} label="Cerrar" onClick={() => setBefore(null)} /></div>
            : chosen ? <div class="hintbar"><Link2 size={15} /><span><b>{chosen.t.name}</b> ({chosen.f.columns.join(', ')}) apunta a <b>{chosen.f.ref_table}</b> ({chosen.f.ref_columns.join(', ')})</span>{!conn(id).isar && <Btn icon={Unlink} disabled={!!locked(id)} title={locked(id)} onClick={() => unlink(chosen)}>Quitar</Btn>}</div>
            : hint && !conn(id).isar && tables.length > 0 && <div class="hintbar"><TextCursorInput size={15} /><span>Doble clic en el fondo crea una tabla. Arrastra el punto de un campo hasta otra tabla para relacionarlas.</span><IconBtn icon={X} label="Entendido" onClick={() => { setHint(false); localStorage.setItem('diagram-hint', '1') }} /></div>}
        </div>
      )}
    </div>
  )
}
