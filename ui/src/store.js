import { invoke } from '@tauri-apps/api/core'
import { emit } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { useEffect, useState } from 'preact/hooks'
import { confirmJobs } from './jobs.js'
import { size } from './values.js'

export const call = invoke

/** Cada ventana guarda sus pestañas aparte; la primera, con los nombres de siempre. */
export const ME = getCurrentWindow().label
const own = (k, w = ME) => (w === 'main' ? k : `${k}:${w}`)

const read = (k, d) => {
  try { return JSON.parse(localStorage.getItem(k)) ?? d } catch { return d }
}
export const persist = (k, v) => localStorage.setItem(k, JSON.stringify(v))

export const S = {
  conns: [],
  projects: [], // proyectos conocidos: { path, name, error }
  project: null, // el abierto: { path, name, databases }; projects.jsx
  open: {}, // id -> { version, dbs, objects: { db: [] }, expanded: { db: true } }
  busy: {}, // id de conexión -> conectando
  tabs: [],
  active: null,
  dialog: null,
  menu: null,
  toasts: [],
  tour: null, // recorrido en marcha
  palette: false,
  theme: read('theme', 'system'),
  side: read('side', true),
  sideWidth: read('sideWidth', 272),
  history: read('history', []), // consultas ejecutadas y favoritas: library.jsx
  favorites: read('favorites', []),
  sqlHeight: read('sqlHeight', 230),
  prefs: { density: 'normal', motion: true, code: 13.5, page: 500, wrap: false, upper: true, drafts: true, tours: true, ...read('prefs', {}) },
}
const subs = new Set()
export function set(patch) {
  if (typeof patch === 'function') patch = patch(S)
  Object.assign(S, patch)
  subs.forEach((f) => f())
  if (['tabs', 'active', 'open', 'project'].some((k) => k in patch)) saveDrafts(true) // un cierre inesperado tampoco pierde lo abierto
}
export function useStore() {
  const [, tick] = useState(0)
  useEffect(() => {
    const f = () => tick((n) => n + 1)
    subs.add(f)
    return () => subs.delete(f)
  }, [])
  return S
}

let seq = 0
export const uid = () => `t${Date.now().toString(36)}${seq++}${ME.slice(-4)}` // único también entre ventanas

export function toast(text, kind = 'info') {
  const id = uid()
  set({ toasts: [...S.toasts, { id, text: String(text), kind }] })
}
/**
 * Orden larga: enseña un aviso con las filas que lleva y «Detener». `run(job)` recibe el nombre con el que Rust la conoce.
 * Devuelve undefined si se detuvo.
 */
export async function long(text, id, run) {
  const job = `io:${uid()}`
  let stopped = false
  const t = { id: job, text, kind: 'info', stop: () => { stopped = true; call('cancel', { id, tab: job }).catch(() => {}) } }
  set({ toasts: [...S.toasts, t] })
  const every = setInterval(async () => {
    const n = await call('job_rows', { id, job }).catch(() => 0)
    if (n && S.toasts.includes(t)) { t.rows = n; set({}) }
  }, 500)
  try { return await run(job) } catch (e) {
    if (!stopped) throw e
    toast(`${text.replace(/\.$/, '')}: detenido.`)
  } finally {
    clearInterval(every)
    dismiss(job)
  }
}
export const dismiss = (id) => set({ toasts: S.toasts.filter((t) => t.id !== id) })

/** Abre un diálogo y espera su resultado (undefined si se cancela). */
export const ask = (type, props = {}) =>
  new Promise((done) => set({ dialog: { type, props, done: (v) => { set({ dialog: null }); done(v) } } }))

export const conn = (id) => S.conns.find((c) => c.id === id)
/** Motor que se enseña: una base Isar se consulta en una copia SQLite. */
export const kindOf = (c) => (c?.isar ? 'isar' : c?.engine)
export const label = (o) => (o.schema && o.schema !== 'public' ? `${o.schema}.${o.name}` : o.name)

/** Motivo por el que no se puede escribir en esa conexión, o undefined. Rust lo impide igualmente. */
export const locked = (id) => (conn(id)?.isar ? 'Las bases de datos Isar son de solo lectura' : conn(id)?.read_only ? 'La conexión es de solo lectura' : undefined)

/** La primera vez que se usa un servidor SSH enseña su huella y, si se acepta, repite la orden. */
async function trusting(f) {
  try { return await f() } catch (e) {
    const [mark, host, type, print] = String(e).split('|')
    if (mark !== 'HUELLA') throw e
    if (!(await ask('trust', { host, type, print }))) throw 'No se aceptó la huella del servidor SSH.'
    await call('ssh_trust', { host, print })
    return trusting(f)
  }
}

/** Ejecuta SQL del editor. En producción, Rust devuelve las sentencias peligrosas y aquí se pregunta. */
export async function runSql(args) {
  try { return await call('run_sql', args) } catch (e) {
    const m = String(e)
    if (!m.startsWith('CONFIRMAR|')) throw e
    if (!(await ask('risk', { name: conn(args.id).name, risks: JSON.parse(m.slice(10)) }))) return null
    return call('run_sql', { ...args, sure: true })
  }
}

/** Avisa a las demás ventanas de que cambiaron las conexiones o los proyectos. */
export const share = () => emit('conns', ME)

export async function loadConns() {
  try {
    const conns = await call('connections')
    set({ conns })
    // Qué conexión corresponde a cada base del proyecto pudo cambiar
    const path = S.project?.path
    const project = path && (await call('project_open', { path }))
    if (path && S.project?.path === path) set({ project })
  } catch (e) { toast(e, 'error') }
}

/** Conecta y, si es un archivo Isar grande, pregunta antes de copiarlo. Devuelve null si se cancela. */
async function link(args) {
  try { return await trusting(() => call('connect', args)) } catch (e) {
    const [mark, bytes] = String(e).split('|')
    if (mark !== 'GRANDE') throw e
    const ok = await ask('confirm', { title: `«${conn(args.id).name}» ocupa ${size(Number(bytes))}`, text: 'Para consultarla se hace una copia temporal en el disco, de un tamaño parecido, y puede tardar un poco. El archivo original no cambia. La copia se borra al desconectar.', action: 'Hacer la copia y abrir' })
    return ok ? call('connect', { ...args, sure: true }) : null
  }
}

/** «Actualizar»: con Isar vuelve a leer el archivo, porque la copia no cambia sola; con los demás, `f`. */
export async function refresh(id, f) {
  const c = conn(id)
  if (!c.isar) return f()
  if (S.busy[id]) return
  set({ busy: { ...S.busy, [id]: true } })
  try {
    await call('connect', { id, password: null, sshSecret: null, sure: true })
    dispatchEvent(new CustomEvent('schema-changed', { detail: { id, db: 'main' } }))
    toast(`«${c.name}» está al día con su archivo.`)
  } catch (e) {
    toast(`No se pudo volver a leer «${c.name}» y sigues viendo los datos de antes. ${e}`, 'error')
  } finally {
    set({ busy: { ...S.busy, [id]: false } })
  }
}

/** `bare`: sin recuperar consultas, para una pestaña que llega de otra ventana. */
export async function connect(id, password = null, quiet = false, sshSecret = null, bare = false) {
  if (S.open[id]) return true
  const c = conn(id)
  if (c.engine !== 'sqlite' && !c.save_password && (password === null || (c.ssh && sshSecret === null)) && !(await call('is_open', { id }))) {
    const r = await ask('password', { conn: c, password })
    if (!r) return false
    ;({ password, sshSecret } = r)
  }
  set({ busy: { ...S.busy, [id]: true } })
  try {
    const r = await link({ id, password, sshSecret })
    if (!r) return false
    const first = c.engine === 'sqlite' ? 'main' : r.databases.find((d) => d === c.database)
    set({ open: { ...S.open, [id]: { version: r.version, dbs: r.databases, objects: {}, expanded: {}, shown: true, index: {}, dbSize: {} } } })
    weigh(id)
    persist('recent', [id, ...read('recent', []).filter((x) => x !== id)])
    const { [id]: loose = [], ...others } = read('loose', {})
    const drafts = S.prefs.drafts && !bare ? [...(read(own('drafts'), {})[id] ?? []), ...loose] : []
    if (loose.length && !bare) persist('loose', others)
    if (drafts.length) {
      const back = drafts.map(({ on, ...d }) => ({ kind: 'sql', ...d, conn: d.kind === 'compare' ? d.conn : id, id: uid(), cold: true }))
      const fresh = back.filter((t) => t.kind === 'sql' || !S.tabs.some((x) => same(x, t)))
      const last = fresh.find((t) => t === back[drafts.findIndex((d) => d.on)])
      // Al arrancar vuelven en el orden en que estaban, aunque una conexión tarde más que otra
      set({ tabs: starting ? [...S.tabs, ...fresh].sort((a, b) => (a.at ?? 1e9) - (b.at ?? 1e9)) : [...S.tabs, ...fresh], ...(!S.active && last && { active: last.id }) })
    }
    if (first) {
      await expand(id, first, true)
      if (!quiet) openTab({ kind: 'db', conn: id, db: first })
    }
    return true
  } catch (e) {
    toast(`No se pudo conectar con ${c.name}. ${e}`, 'error')
    return false
  } finally {
    set({ busy: { ...S.busy, [id]: false } })
  }
}

export async function disconnect(id) {
  if (!(await confirmPending(S.tabs.filter((t) => t.conn === id))) || !(await confirmJobs(id))) return false
  saveDrafts()
  const { [id]: _, ...open } = S.open
  const tabs = S.tabs.filter((t) => t.conn !== id && t.a?.id !== id && t.b?.id !== id)
  set({ open, tabs, active: tabs.some((t) => t.id === S.active) ? S.active : (tabs.at(-1)?.id ?? null) })
  await call('disconnect', { id })
  return true
}

let starting = false
/** Al arrancar: vuelve a conectar y a abrir lo que había al cerrar. */
export async function restore() {
  const was = S.prefs.drafts && read(own('session'), null)
  if (!was) return
  starting = true
  try {
    if (was.project && !S.project) await call('project_open', { path: was.project }).then((project) => set({ project }), () => {}) // el archivo ya no está
    const list = was.open.filter(([id]) => conn(id))
    const back = async ([id, dbs]) => { if (await connect(id, null, true)) for (const db of dbs) if (S.open[id]?.dbs.includes(db)) await expand(id, db, true) }
    // Las que pueden preguntar algo van después y de una en una: solo cabe un diálogo
    const quiet = ([id]) => { const c = conn(id); return !c.isar && !c.ssh && (c.engine === 'sqlite' || c.save_password) }
    await Promise.all(list.filter(quiet).map(back))
    for (const x of list.filter((x) => !quiet(x))) {
      while (S.dialog) await new Promise((r) => setTimeout(r, 200))
      await back(x)
    }
  } finally {
    starting = false
    saveDrafts(true)
  }
}

const patchOpen = (id, p) => S.open[id] && set({ open: { ...S.open, [id]: { ...S.open[id], ...p } } })

export async function loadObjects(id, db) {
  try {
    const list = await call('objects', { id, db })
    patchOpen(id, { objects: { ...S.open[id]?.objects, [db]: list } })
  } catch (e) {
    toast(e, 'error')
  }
  weigh(id, db)
  // Rutinas, triggers y eventos van aparte: no hacen esperar a las tablas. Si falla, queda el motivo en su lugar
  const programs = await call('programs', { id, db }).catch(String)
  patchOpen(id, { programs: { ...S.open[id]?.programs, [db]: programs } })
}
/** Tamaños y nombres de las tablas, en segundo plano. Sin `db`, los de todo el servidor. */
export async function weigh(id, db = '') {
  if (!db && conn(id).engine === 'sqlite') return // ya llega con sus tablas
  const r = await call('weight', { id, db }).catch(() => null) // solo es un dato de más: sin permiso, no se enseña
  const o = S.open[id]
  if (!o) return
  const index = { ...o.index }, objects = { ...o.objects }
  // Leídas quedan también las vacías y las que no se dejan leer: el buscador no las espera
  for (const d of db ? [db] : conn(id).engine === 'mysql' ? o.dbs : []) index[d] ??= []
  if (!r) return patchOpen(id, { index })
  const by = Object.groupBy(r.tables, (t) => t.db)
  if (db) by[db] ??= []
  for (const [d, list] of Object.entries(by)) {
    index[d] = list
    const of = new Map(list.map((t) => [`${t.schema}.${t.name}`, t.bytes]))
    if (objects[d]) objects[d] = objects[d].map((x) => ({ ...x, bytes: of.get(`${x.schema}.${x.name}`) ?? x.bytes }))
  }
  patchOpen(id, { index, objects, dbSize: conn(id).isar ? {} : { ...o.dbSize, ...r.dbs } })
}
export async function expand(id, db, on) {
  patchOpen(id, { expanded: { ...S.open[id].expanded, [db]: on } })
  if (on && !S.open[id].objects[db]) await loadObjects(id, db)
}
export const toggleConn = (id) => patchOpen(id, { shown: !S.open[id].shown })
export async function reloadDbs(id) {
  try { patchOpen(id, { dbs: await call('databases', { id }) }); weigh(id) } catch (e) { toast(e, 'error') }
}

/** Abre el comparador con la base dada como origen. */
export const compareWith = (id, db) => openTab({ kind: 'compare', conn: id ?? null, db: db ?? null, a: id ? { id, db } : undefined })

const same = (a, b) => a.kind === b.kind && a.conn === b.conn && a.db === b.db && a.schema === b.schema && a.name === b.name && a.ptype === b.ptype && a.ident === b.ident && a.table === b.table && a.fresh === b.fresh
export function openTab(t) {
  const hit = t.kind !== 'sql' && S.tabs.find((x) => same(x, t))
  if (hit) return set({ active: hit.id })
  const tab = { id: uid(), ...t }
  // Ir de tabla en tabla reutiliza una sola pestaña, salvo que tenga cambios sin guardar
  const old = t.temp && S.tabs.find((x) => x.temp && !pending.get(x.id))
  set({ tabs: old ? S.tabs.map((x) => (x === old ? tab : x)) : [...S.tabs, tab], active: tab.id })
  if (!old) return
  pending.delete(old.id)
  call('close_tab', { id: old.conn, tab: old.id })
}
/** Pestañas que ya tienen algo que enseñar. Hasta entonces sigue a la vista la anterior. */
export const settled = new Set()
export const settle = (id) => { if (!settled.has(id)) { settled.add(id); set({}) } }
/** La pestaña temporal se queda: se trabajó en ella o se pidió. */
export const keepTab = (id = S.active) => S.tabs.some((t) => t.id === id && t.temp) && patchTab(id, { temp: false })
/** `q`: filtro con el que se abre: { search } o { conds }. */
export const openTable = (id, db, o, q) => {
  const t = { kind: 'table', conn: id, db, schema: o.schema, name: o.name, view: o.view }
  const hit = q && S.tabs.find((x) => same(x, t))
  if (q) keepTab() // al saltar por una relación, la tabla de la que se sale no se pierde
  openTab({ ...t, temp: true, ...(q && { q }) })
  if (hit?.cold) return patchTab(hit.id, { q, cold: false }) // aún no se había pintado: nace ya con el filtro
  if (hit) dispatchEvent(new CustomEvent('table-query', { detail: { tab: hit.id, q } }))
}
export function newSql(id, db, sql = '', name) {
  id ??= current()?.conn ?? Object.keys(S.open)[0]
  if (!id) return toast('Abre primero una conexión.')
  const cur = current()
  db ??= cur?.conn === id ? cur.db : (S.open[id].dbs.includes(conn(id).database) ? conn(id).database : conn(id).engine === 'sqlite' ? 'main' : '')
  const n = S.tabs.filter((t) => t.kind === 'sql').length + 1
  openTab({ kind: 'sql', conn: id, db, sql, title: name ?? `Consulta ${n}` })
}
export const current = () => S.tabs.find((t) => t.id === S.active)
export const patchTab = (id, p) => set({ tabs: S.tabs.map((t) => (t.id === id ? { ...t, ...p } : t)) })

/** Pestañas con filas o código sin guardar. */
export const pending = new Map()
export async function confirmPending(tabs) {
  const n = tabs.filter((t) => pending.get(t.id)).length
  if (!n) return true
  return !!(await ask('confirm', {
    title: n === 1 ? 'Hay cambios sin guardar' : `Hay cambios sin guardar en ${n} pestañas`,
    text: tabs.some((t) => t.kind === 'program' && pending.get(t.id)) ? 'Si continúas, se pierde lo que hayas escrito desde la última vez que guardaste.' : 'Si continúas, las filas editadas vuelven a su valor anterior.',
    action: 'Descartar cambios',
    danger: true,
  }))
}

export async function closeTabs(gone) {
  if (!gone.length || !(await confirmPending(gone))) return
  const ids = new Set(gone.map((t) => t.id))
  // Pasa a la siguiente que quede a la derecha; si no hay, a la última
  const i = S.tabs.findIndex((t) => t.id === S.active)
  const tabs = S.tabs.filter((t) => !ids.has(t.id))
  set({ tabs, active: ids.has(S.active) ? ((S.tabs.slice(i).find((t) => !ids.has(t.id)) ?? tabs.at(-1))?.id ?? null) : S.active })
  saveDrafts()
  for (const t of gone) {
    pending.delete(t.id)
    for (const c of new Set([t.conn, t.a?.id, t.b?.id])) if (c) call('close_tab', { id: c, tab: t.id })
  }
}
export const closeTab = (id) => closeTabs(S.tabs.filter((t) => t.id === id))

let timer
const KEEP = ['kind', 'db', 'schema', 'name', 'view', 'temp', 'title', 'ident', 'table', 'ptype', 'program', 'a', 'b', 'sql']
/** Lo que se guarda de una pestaña; nada si no se puede volver a abrir. Una simulación vuelve con su SQL y sin su copia. */
const kept = (t, at) => !t.fresh && (t.kind !== 'sql' || t.sql?.trim()) && !(t.sql?.length >= 5e5) && { ...Object.fromEntries(KEEP.filter((k) => t[k] != null && t[k] !== false).map((k) => [k, t[k]])), ...(t.kind === 'compare' && { conn: t.conn }), at, ...(t.id === S.active && { on: true }) }
/** Las pestañas abiertas vuelven al conectar, y las conexiones abiertas al arrancar. */
export function saveDrafts(later) {
  clearTimeout(timer)
  if (parked) return
  if (later) return void (timer = setTimeout(saveDrafts, 600))
  if (!S.prefs.drafts) return persist(own('drafts'), {}), persist(own('session'), null)
  if (!starting) persist(own('session'), { project: S.project?.path, open: Object.entries(S.open).map(([id, o]) => [id, Object.keys(o.expanded).filter((d) => o.expanded[d])]) })
  // shortcut: no se recuperan consultas de más de 500.000 letras; guardarlas en un archivo si alguien las necesita
  const mine = Object.keys(S.open).map((id) => [id, S.tabs.map((t, i) => (t.a?.id || t.conn) === id && kept(t, i)).filter(Boolean)])
  return (saving = saving.then(async () => {
    for (const [id, list] of mine) for (const d of list) if (d.sql) d.sql = await redact(id, d.sql)
    if (!parked) persist(own('drafts'), { ...read(own('drafts'), {}), ...Object.fromEntries(mine) })
  }).catch(() => {}))
}
let parked = false
/** Se cierra esta ventana y quedan otras: no vuelve al arrancar, pero sus consultas salen la próxima vez que se conecte a su servidor. */
export function park() {
  parked = true
  clearTimeout(timer)
  const loose = read('loose', {})
  for (const [id, l] of Object.entries(read(own('drafts'), {}))) { const some = l.filter((d) => d.sql).map(({ on, at, ...d }) => d); if (some.length) loose[id] = [...(loose[id] ?? []), ...some] }
  persist('loose', loose)
  forgetWindow(ME)
}
const forgetWindow = (w) => ['drafts', 'session'].forEach((k) => localStorage.removeItem(own(k, w)))
/** Ventanas que quedaron abiertas la última vez, sin contar la primera. Si esta no tenía nada, ocupa el sitio de una. */
export function unloaded() {
  const some = (w) => { const s = read(own('session', w), null); return !!(s?.project || s?.open.length) }
  const all = Object.keys(localStorage).filter((k) => k.startsWith('session:')).map((k) => k.slice(8))
  all.filter((w) => !S.prefs.drafts || !some(w)).forEach(forgetWindow)
  const left = S.prefs.drafts ? all.filter(some) : []
  if (left.length && !some(ME)) {
    const w = left.shift()
    for (const k of ['drafts', 'session']) persist(k, read(own(k, w), null))
    forgetWindow(w)
  }
  return left
}
let saving = Promise.resolve() // en orden: el último guardado manda

/** La consulta tal como se puede guardar en el equipo: sin las contraseñas que fije. */
export const redact = (id, sql) => call('redact', { engine: conn(id)?.engine ?? 'mysql', sql })

/** Enseña el SQL de un cambio y lo aplica si se acepta. `note`: aviso que se lee antes de aceptar. */
export async function change(id, db, ch, { title, action, danger, type, note } = {}) {
  if (locked(id)) return toast(`${locked(id)} y no admite cambios.`), false
  let sql
  try { sql = await call('plan', { id, change: ch }) } catch (e) { return toast(e, 'error'), false }
  const ok = await ask('sql', { id, title, action, danger, type, note, sql, run: () => call('apply', { id, db, change: ch }) })
  if (!ok) return false
  dispatchEvent(new CustomEvent('schema-changed', { detail: { id, db } }))
  return true
}

export function openMenu(e, items, more) {
  e.preventDefault()
  e.stopPropagation()
  items = items.filter(Boolean).filter((m, i, l) => m !== '-' || (i && l[i + 1] && l[i + 1] !== '-')) // sin rayas sueltas
  if (!items.length) return
  const r = e.currentTarget.getBoundingClientRect()
  const byKey = e.type === 'click' ? !e.detail : e.button !== 2
  const under = e.type === 'click' || !e.clientX
  set({ menu: { ...(under ? { x: r.left, y: r.bottom + 4, up: r.top - 4, min: r.width } : { x: e.clientX, y: e.clientY }), byKey, items, from: document.activeElement, ...more } })
}

export function applyTheme() {
  const dark = matchMedia('(prefers-color-scheme: dark)').matches
  const root = document.documentElement
  root.dataset.theme = S.theme === 'system' ? (dark ? 'dark' : 'light') : S.theme
  root.dataset.density = S.prefs.density
  root.dataset.motion = S.prefs.motion ? 'on' : 'off'
  root.style.setProperty('--code', `${S.prefs.code}px`)
  // La barra de título de Windows acompaña al tema
  getCurrentWindow().setTheme(S.theme === 'system' ? null : S.theme).catch(() => {})
}
export function setTheme(theme) {
  set({ theme })
  persist('theme', theme)
  if (document.startViewTransition && S.prefs.motion && !matchMedia('(prefers-reduced-motion: reduce)').matches) document.startViewTransition(applyTheme)
  else applyTheme()
}
export function setPref(k, v) {
  set({ prefs: { ...S.prefs, [k]: v } })
  persist('prefs', S.prefs)
  applyTheme()
}

/** Cambio que añade el campo de `ColumnDialog`, con su clave foránea si la lleva. */
export const addColumn = ({ fk, ...column }) => (fk ? { op: 'add_fk', ...fk, new_column: column } : { op: 'add_column', column })
