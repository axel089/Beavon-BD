import '@fontsource-variable/hanken-grotesk'
import '@fontsource-variable/source-serif-4'
import '@fontsource-variable/jetbrains-mono'
import './styles.css'
import './tools.css'
import { render } from 'preact'
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks'
import { Activity, ArrowLeft, ArrowRight, CircleQuestionMark, Database, Ellipsis, Eye, FileCode2, FileUp, FlaskConical, GitCompareArrows, History, ListPlus, Pin, Plus, RefreshCw, Search, SquareArrowOutUpRight, SquareTerminal, Star, Table2, TextCursorInput, TextSearch, UserRoundCog, Workflow, X } from 'lucide-preact'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { S, applyTheme, ask, call, closeTab, closeTabs, compareWith, confirmPending, conn, connect, current, keepTab, kindOf, label, loadConns, loadObjects, locked, newSql, openMenu, openTab, openTable, patchTab, pending, persist, refresh, saveDrafts, set, settle, settled, useStore, restore } from './store.js'
import { EnvBar, EnvTag } from './env.jsx'
import { Badge, ENGINES, Logo, Sidebar, Topbar, dbMenu, editConn, newTable, tableMenu, toggleSide } from './sidebar.jsx'
import { exportData, openPath, openPending, openSqlFile } from './files.js'
import { ProjectHome, ProjectList, loadProjects } from './projects.jsx'
import { confirmJobs } from './jobs.js'
import { offer, startTour } from './tour.js'
import { Tour } from './tour.jsx'
import { Dialog } from './dialogs.jsx'
import { Btn, Help, IconBtn, Menu, Resizer, Tips, Toasts, calm, leave, useKey } from './ui.jsx'
import { Skeleton, TableTab } from './table.jsx'
import { SqlTab } from './sql.jsx'
import { cleanSaved, openSaved } from './library.jsx'
import { DiagramTab } from './diagram.jsx'
import { CompareTab } from './compare.jsx'
import { VersionsTab } from './versions.jsx'
import { SimulateTab } from './simulate.jsx'
import { leaveWindow, linkWindows, moveTab, newWindow, reopen } from './windows.js'
import { KIND, PICON, ProgramList, ProgramTab, createMenu, openProgram } from './programs.jsx'
import { ProcsTab } from './server.jsx'
import { UsersTab } from './users.jsx'
import { HuntTab, huntIn } from './hunt.jsx'
import { OutputPanel } from './output.jsx'
import { num, plural, size } from './values.js'

function Home() {
  if (S.project) return <ProjectHome />
  const h = new Date().getHours()
  const hi = h < 6 || h >= 20 ? 'Buenas noches' : h < 12 ? 'Buenos días' : 'Buenas tardes'
  const recent = JSON.parse(localStorage.getItem('recent') ?? '[]')
  const list = [...S.conns].sort((a, b) => (recent.indexOf(a.id) + 1 || 99) - (recent.indexOf(b.id) + 1 || 99))
  return (
    <div class="home"><div>
      <h1><Logo size={52} />{hi}</h1>
      {list.length ? (
        <><p>Elige una conexión para empezar.</p>
          <ul>{list.map((c) => (
            <li key={c.id}><button type="button" disabled={S.busy[c.id]} onClick={async () => (S.open[c.id] ? openTab({ kind: 'db', conn: c.id, db: c.database && c.engine !== 'sqlite' ? c.database : S.open[c.id].dbs[0] }) : connect(c.id))}>
              <Badge engine={kindOf(c)} /><b>{c.name}</b><EnvTag c={c} /><span>{c.engine === 'sqlite' ? c.database : `${c.user}@${c.host}:${c.port}`}</span>{S.busy[c.id] ? <i class="spin" /> : S.open[c.id] && <em>Conectada</em>}</button></li>
          ))}</ul>
          <Btn icon={Plus} onClick={() => editConn()}>Nueva conexión</Btn></>
      ) : (
        <><p>Conecta un servidor MySQL o PostgreSQL, o abre un archivo SQLite o Isar. La conexión queda guardada para la próxima vez.</p><Btn icon={Plus} kind="pri" onClick={() => editConn()}>Nueva conexión</Btn></>
      )}
      <ProjectList />
    </div></div>
  )
}

function DbTab({ tab }) {
  const { conn: id, db } = tab
  const [q, setQ] = useState('')
  const c = conn(id)
  const all = S.open[id]?.objects[db]
  useEffect(() => { if (!all) loadObjects(id, db) }, [])
  useEffect(() => { if (all) settle(tab.id) }, [all])
  const list = all?.filter((o) => label(o).toLowerCase().includes(q.toLowerCase()))
  const bytes = all?.reduce((n, o) => n + (o.bytes ?? 0), 0)
  return (
    <div class="tabbody">
      <div class="pane dbview">
        <header>
          <div><h1>{db === 'main' && c.engine === 'sqlite' ? c.name : db}<Help id={c.isar ? 'isar' : 'db'} /></h1><p class="dim">{ENGINES[kindOf(c)]} {S.open[id]?.version.split(/[-\s]/)[0]}{all && `, ${plural(all.length, 'objeto', 'objetos')}`}{bytes ? `, ${size(bytes)}` : ''}</p></div>
          <span class="grow" />
          <Btn icon={Workflow} onClick={() => openTab({ kind: 'diagram', conn: id, db })}>Diagrama</Btn><Btn icon={GitCompareArrows} onClick={() => compareWith(id, db)}>Comparar</Btn><Btn icon={History} onClick={() => openTab({ kind: 'versions', conn: id, db })}>Versiones</Btn><Btn icon={SquareTerminal} onClick={() => newSql(id, db)}>Consulta</Btn>{!c.isar && <><Btn icon={ListPlus} disabled={!!locked(id)} title={locked(id) ?? 'Vista, función, trigger…'} onClick={(e) => openMenu(e, createMenu(id, db))}>Nuevo</Btn><Btn icon={Plus} kind="pri" disabled={!!locked(id)} title={locked(id)} onClick={() => newTable(id, db)}>Nueva tabla</Btn></>}
        </header>
        <div class="tools">
          <div class="search"><Search size={15} strokeWidth={1.75} /><input type="search" placeholder="Filtrar por nombre" aria-label="Filtrar por nombre" value={q} onInput={(e) => setQ(e.currentTarget.value)} /></div><span class="grow" />
          <Btn kind="ghost" icon={TextSearch} title="Buscar un texto en todas las tablas (Ctrl + Mayús + F)" onClick={() => huntIn(id, db)}>Buscar en la BD</Btn><Btn kind="ghost" icon={FileUp} onClick={() => exportData(id, db)}>Exportar</Btn>{c.isar ? <Btn kind="ghost" icon={RefreshCw} busy={S.busy[id]} title="Vuelve a leer el archivo Isar" onClick={() => refresh(id)}>Actualizar</Btn> : <><Btn kind="ghost" icon={FileCode2} onClick={() => openSqlFile({ id, db })}>Archivo SQL</Btn><IconBtn icon={RefreshCw} label="Actualizar" onClick={() => loadObjects(id, db)} /></>}
        </div>
        {!all ? <Skeleton /> : !all.length ? <div class="idle"><Table2 size={28} strokeWidth={1.5} /><p>Esta base de datos no tiene tablas.</p>{!c.isar && <><p class="dim">Crea la primera o ejecuta un archivo SQL.</p><Btn icon={Plus} disabled={!!locked(id)} title={locked(id)} onClick={() => newTable(id, db)}>Nueva tabla</Btn></>}</div> : !list.length ? <div class="idle"><Search size={28} strokeWidth={1.5} /><p>Ninguna tabla coincide con «{q}».</p></div> : (
          <table class="plain rows">
            <thead><tr><th>Nombre</th><th class="num">Filas aprox.</th><th class="num">Tamaño</th><th>Notas</th><th /></tr></thead>
            <tbody>{list.map((o) => (
              <tr key={`${o.schema}.${o.name}`} onClick={() => openTable(id, db, o)} onContextMenu={(e) => openMenu(e, tableMenu(id, db, o))}>
                <td>{o.view ? <Eye size={15} strokeWidth={1.75} /> : <Table2 size={15} strokeWidth={1.75} />}<button type="button" class="link">{label(o)}</button></td>
                <td class="num">{num(o.rows)}</td><td class="num">{size(o.bytes)}</td><td class="dim">{o.view ? ['Vista', o.note].filter((x) => x && x !== 'VIEW').join(' ') : o.note}</td>
                <td class="ops"><IconBtn icon={Ellipsis} label={`Opciones de ${o.name}`} onClick={(e) => openMenu(e, tableMenu(id, db, o))} /></td>
              </tr>
            ))}</tbody>
          </table>
        )}
        <ProgramList id={id} db={db} q={q} />
      </div>
    </div>
  )
}

function Palette() {
  const [q, setQ] = useState('')
  const [i, setI] = useState(0)
  const ref = useRef()
  const items = useMemo(() => {
    const out = []
    for (const [id, o] of Object.entries(S.open)) {
      const c = conn(id)
      for (const [db, list] of Object.entries(o.objects)) for (const t of list ?? []) out.push({ icon: t.view ? Eye : Table2, text: label(t), note: c.engine === 'sqlite' ? c.name : `${c.name}, ${db}`, run: () => openTable(id, db, t) })
      if (c.engine !== 'sqlite') for (const db of o.dbs) out.push({ icon: Database, text: db, note: c.name, run: () => openTab({ kind: 'db', conn: id, db }) })
      for (const db of Object.keys(o.objects)) out.push({ icon: Workflow, text: `Diagrama de ${c.engine === 'sqlite' ? c.name : db}`, note: c.name, run: () => openTab({ kind: 'diagram', conn: id, db }) }, { icon: TextSearch, text: `Buscar en toda la base de datos ${c.engine === 'sqlite' ? c.name : db}`, note: c.name, run: () => huntIn(id, db) })
      for (const [db, list] of Object.entries(o.programs ?? {})) for (const p of Array.isArray(list) ? list : []) out.push({ icon: PICON[p.kind], text: label(p), note: `${KIND[p.kind]}, ${c.engine === 'sqlite' ? c.name : db}`, run: () => openProgram(id, db, p) })
      if (c.engine !== 'sqlite') out.push({ icon: Activity, text: `Procesos de ${c.name}`, run: () => openTab({ kind: 'procs', conn: id }) }, { icon: UserRoundCog, text: `Usuarios de ${c.name}`, run: () => openTab({ kind: 'users', conn: id }) })
    }
    for (const f of S.favorites) out.push({ icon: Star, text: f.name, note: conn(f.conn)?.name ?? 'Favorita', run: () => openSaved(f, current()) })
    for (const c of S.conns) if (!S.open[c.id]) out.push({ icon: () => <Badge engine={kindOf(c)} />, text: c.name, note: 'Conectar', run: () => connect(c.id) })
    out.push({ icon: CircleQuestionMark, text: 'Ayuda y recorridos', run: () => ask('settings', { page: 'help' }) }, { icon: Plus, text: 'Nueva conexión', run: () => editConn() }, { icon: SquareArrowOutUpRight, text: 'Nueva ventana', run: () => newWindow() }, { icon: GitCompareArrows, text: 'Comparar BD', run: () => compareWith() }, { icon: FlaskConical, text: 'Nueva simulación', run: () => ask('simulate') })
    if (Object.keys(S.open).length) out.push({ icon: SquareTerminal, text: 'Nueva consulta', run: () => newSql() })
    return out
  }, [])
  const s = q.toLowerCase()
  const hits = items.filter((x) => x.text.toLowerCase().includes(s)).sort((a, b) => b.text.toLowerCase().startsWith(s) - a.text.toLowerCase().startsWith(s)).slice(0, 60)
  const close = () => set({ palette: false })
  const go = (x) => { close(); x?.run() }
  useLayoutEffect(() => { const d = ref.current; d.showModal(); return () => { leave(d); d.close() } }, [])
  useEffect(() => { ref.current.querySelector('[aria-selected=true]')?.scrollIntoView({ block: 'nearest' }) }, [i])
  return (
    <dialog class="palette" ref={ref} aria-label="Buscar" onCancel={(e) => { e.preventDefault(); close() }} onClick={(e) => e.target === ref.current && close()}>
      <input autofocus role="combobox" aria-expanded="true" aria-controls="hits" aria-activedescendant={`hit${i}`} value={q} placeholder="Buscar tablas, bases de datos, conexiones y favoritas" spellcheck={false} onInput={(e) => { setQ(e.currentTarget.value); setI(0) }}
        onKeyDown={(e) => {
          if (e.key === 'ArrowDown') setI(Math.min(hits.length - 1, i + 1))
          else if (e.key === 'ArrowUp') setI(Math.max(0, i - 1))
          else if (e.key === 'Enter') go(hits[i])
          else return
          e.preventDefault()
        }} />
      <div id="hits" role="listbox">{hits.map((x, n) => <button type="button" tabIndex={-1} role="option" id={`hit${n}`} key={n} aria-selected={n === i} onPointerMove={() => n !== i && setI(n)} onClick={() => go(x)}><x.icon size={16} strokeWidth={1.75} /><span>{x.text}</span><small>{x.note}</small></button>)}
        {!hits.length && <p class="dim">Nada coincide con «{q}». Solo se buscan tablas de bases de datos ya abiertas.</p>}</div>
    </dialog>
  )
}

const ICON = { table: Table2, sql: SquareTerminal, db: Database, diagram: Workflow, compare: GitCompareArrows, versions: History, simulate: FlaskConical, procs: Activity, users: UserRoundCog, hunt: TextSearch }
const dbName = (t) => (conn(t.conn)?.engine === 'sqlite' ? conn(t.conn).name : t.db)
const title = (t) => (t.kind === 'procs' ? 'Procesos' : t.kind === 'users' ? 'Usuarios' : t.kind === 'hunt' ? `Buscar en ${dbName(t)}` : t.kind === 'sql' ? t.title : t.kind === 'compare' ? 'Comparar BD' : t.kind === 'simulate' ? `Simulación de ${dbName(t)}` : t.kind === 'versions' ? `Versiones de ${t.name ? label(t) : dbName(t)}` : t.kind === 'diagram' ? `Diagrama de ${dbName(t)}` : t.kind === 'db' ? dbName(t) : t.kind === 'program' && ['view', 'materialized'].includes(t.ptype) ? `Código de ${label(t)}` : label(t))

const tabMenu = (t) => {
  const i = S.tabs.indexOf(t)
  const move = (to) => { const l = S.tabs.filter((x) => x !== t); l.splice(to, 0, t); set({ tabs: l }) }
  return [
    t.temp && { icon: Pin, text: 'Dejar abierta', run: () => keepTab(t.id) },
    { icon: X, text: 'Cerrar', hint: t.id === S.active ? 'Ctrl W' : undefined, run: () => closeTab(t.id) },
    { text: 'Cerrar las demás', disabled: S.tabs.length < 2, run: () => closeTabs(S.tabs.filter((x) => x !== t)) },
    { text: 'Cerrar las de la derecha', disabled: i === S.tabs.length - 1, run: () => closeTabs(S.tabs.slice(i + 1)) },
    { text: 'Cerrar todas', run: () => closeTabs(S.tabs) },
    '-',
    { icon: ArrowLeft, text: 'Mover a la izquierda', disabled: !i, run: () => move(i - 1) },
    { icon: ArrowRight, text: 'Mover a la derecha', disabled: i === S.tabs.length - 1, run: () => move(i + 1) },
    { icon: SquareArrowOutUpRight, text: 'Pasar a una ventana nueva', run: () => moveTab(t) },
    ...(t.kind === 'sql' ? ['-', { icon: TextCursorInput, text: 'Cambiar nombre…', run: async () => {
      const name = await ask('prompt', { title: 'Cambiar nombre', label: 'Nombre de la consulta', value: t.title, action: 'Cambiar nombre' })
      if (name) { patchTab(t.id, { title: name }); saveDrafts() }
    } }] : []),
  ]
}

/** El contenido de las pestañas. Al abrir una tabla, la anterior sigue a la vista hasta que la nueva tiene sus filas: así no hay huecos ni parpadeos. */
function Views() {
  const shown = useRef()
  const [late, setLate] = useState() // tarda: se enseña ya, con su aviso de carga
  const next = current()
  const ready = !next || !['table', 'db'].includes(next.kind) || settled.has(next.id) || late === next.id
  if (ready || !S.open[shown.current?.conn]) shown.current = next
  const old = shown.current !== next && shown.current?.id !== next?.id ? shown.current : null
  useEffect(() => {
    if (!old) return
    const t = setTimeout(() => setLate(next.id), 250)
    return () => clearTimeout(t)
  }, [!old, next?.id])
  const all = old && !S.tabs.some((t) => t.id === old.id) ? [...S.tabs, old] : [...S.tabs]
  // El segundo clic de un doble clic en la lista cae sobre la tabla recién abierta: no pulsa nada en ella, solo la deja fija
  const press = useRef()
  const twice = (e) => {
    if (e.detail < 2) return void (press.current = S.active)
    if (press.current === S.active) return
    e.stopPropagation()
    e.preventDefault()
    if (e.type === 'dblclick') keepTab()
  }
  const warm = useRef(new Set()) // las que vuelven de otra sesión no piden nada hasta que se miran
  if (next) warm.current.add(next.id)
  // Orden fijo: ordenar las pestañas no debe mover (y reiniciar) el contenido
  return <div class="views" hidden={!next} onClickCapture={twice} onDblClickCapture={twice}>{all.filter((t) => !t.cold || warm.current.has(t.id)).sort((a, b) => (a.id < b.id ? -1 : 1)).map((t) => { const V = VIEW[t.kind], on = t.id === next?.id; return <div key={t.id} class={`view ${old && on ? 'wait' : ''}`} role="tabpanel" hidden={!on && t.id !== old?.id} inert={!on || S.leaving === t.id}><V tab={t} on={on} /></div> })}</div>
}

function Tabs() {
  const ref = useRef()
  const moved = useRef(false)
  useEffect(() => { ref.current.querySelector('[aria-selected=true]')?.scrollIntoView({ block: 'nearest', inline: 'nearest' }) }, [S.active])
  /** Arrastrar para ordenar: la pestaña sigue al puntero, las demás le hacen hueco y el orden se fija al soltar. */
  const drag = (e, t) => {
    moved.current = false
    if (e.button || e.target.closest('.ib')) return
    const strip = ref.current, el = e.currentTarget, x0 = e.clientX, s0 = strip.scrollLeft
    const all = [...strip.children], from = all.indexOf(el)
    const box = all.map((n) => ({ l: n.offsetLeft, w: n.offsetWidth }))
    let to = from, dx = 0, out = false
    const move = (m) => {
      if (!moved.current) {
        if (Math.abs(m.clientX - x0) < 5) return
        moved.current = true
        strip.classList.add('sorting')
        el.classList.add('held')
      }
      // Fuera de la ventana: al soltarla pasará a otra
      out = m.clientX < 0 || m.clientY < 0 || m.clientX > innerWidth || m.clientY > innerHeight
      el.classList.toggle('out', out)
      const r = strip.getBoundingClientRect()
      if (m.clientX > r.right - 24) strip.scrollLeft += 8
      else if (m.clientX < r.left + 24) strip.scrollLeft -= 8
      const last = box.at(-1)
      dx = Math.max(-box[from].l, Math.min(last.l + last.w - box[from].l - box[from].w, m.clientX - x0 + strip.scrollLeft - s0))
      const l = box[from].l + dx, end = l + box[from].w
      to = from
      while (to > 0 && l < box[to - 1].l + box[to - 1].w / 2) to--
      while (to < all.length - 1 && end > box[to + 1].l + box[to + 1].w / 2) to++
      all.forEach((n, i) => { n.style.transform = i === from ? `translateX(${dx}px)` : `translateX(${i > from && i <= to ? -box[from].w - 3 : i < from && i >= to ? box[from].w + 3 : 0}px)` })
    }
    const up = (u) => {
      for (const [k, f] of [['pointermove', move], ['pointerup', up], ['pointercancel', up]]) removeEventListener(k, f)
      if (!moved.current) return
      strip.classList.remove('sorting')
      const was = el.getBoundingClientRect().left
      all.forEach((n) => { n.style.transform = '' })
      el.classList.remove('held', 'out')
      if (out && u.type === 'pointerup') return void moveTab(t, true)
      if (to !== from && u.type === 'pointerup' && S.tabs.includes(t)) { const l = S.tabs.filter((x) => x !== t); l.splice(to, 0, t); set({ tabs: l }); saveDrafts(true) }
      // Se asienta desde donde se soltó
      requestAnimationFrame(() => { if (!calm()) el.animate([{ transform: `translateX(${was - el.getBoundingClientRect().left}px)` }, { transform: 'none' }], { duration: 160, easing: 'cubic-bezier(.2,.8,.2,1)' }) })
    }
    for (const [k, f] of [['pointermove', move], ['pointerup', up], ['pointercancel', up]]) addEventListener(k, f)
  }
  const key = (e) => {
    const d = { ArrowLeft: -1, ArrowRight: 1 }[e.key]
    if (!d || e.target.role !== 'tab') return
    e.preventDefault()
    const t = S.tabs[(S.tabs.findIndex((x) => x.id === S.active) + d + S.tabs.length) % S.tabs.length]
    set({ active: t.id })
    requestAnimationFrame(() => ref.current.querySelector('[aria-selected=true]')?.focus())
  }
  return (
    <div class="tabs">
      <div class="strip" role="tablist" aria-label="Pestañas" ref={ref} onKeyDown={key} onWheel={(e) => { ref.current.scrollLeft += e.deltaY }}>
        {S.tabs.map((t) => { const I = t.view ? Eye : t.kind === 'program' ? PICON[t.ptype] : ICON[t.kind], on = t.id === S.active; return (
          <div key={t.id} class={`tab ${on ? 'on' : ''} ${t.temp ? 'temp' : ''}`} onDblClick={() => keepTab(t.id)} onPointerDown={(e) => drag(e, t)} onMouseDown={(e) => e.button === 1 && e.preventDefault()} onAuxClick={(e) => e.button === 1 && closeTab(t.id)} onContextMenu={(e) => openMenu(e, tabMenu(t))}>
            <button type="button" role="tab" aria-selected={on} tabIndex={on || (!S.active && t === S.tabs[0]) ? 0 : -1} title={t.kind === 'compare' ? 'Comparar BD' : conn(t.conn)?.engine === 'sqlite' ? conn(t.conn).name : [conn(t.conn)?.name, t.db].filter(Boolean).join(' · ') + (t.temp ? '. Temporal: la próxima tabla que abras ocupará su sitio. Doble clic para dejarla abierta' : '')} onClick={() => !moved.current && set({ active: t.id })}><I size={15} strokeWidth={1.75} /><span>{title(t)}{S.tabs.some((x) => x.conn !== t.conn && title(x) === title(t)) && <small> {conn(t.conn)?.name}</small>}</span><EnvTag c={conn(t.conn ?? t.b?.id)} />{pending.get(t.id) > 0 && <i class="dot" title="Cambios sin guardar" />}</button>
            <IconBtn icon={X} size={13} label={`Cerrar ${title(t)}`} tabIndex={on ? 0 : -1} onClick={() => closeTab(t.id)} />
          </div>
        ) })}
      </div>
      {Object.keys(S.open).length > 0 && <IconBtn icon={Plus} label="Nueva consulta (Ctrl + T)" onClick={() => newSql()} />}
    </div>
  )
}

const VIEW = { table: TableTab, sql: SqlTab, db: DbTab, diagram: DiagramTab, compare: CompareTab, versions: VersionsTab, simulate: SimulateTab, program: ProgramTab, procs: ProcsTab, users: UsersTab, hunt: HuntTab }
function App() {
  useStore()
  useEffect(() => {
    loadProjects()
    let unlink = () => {}
    loadConns().then(async () => { reopen(); await cleanSaved(); restore(); openPending(); unlink = linkWindows(openPending) })
    matchMedia('(prefers-color-scheme: dark)').addEventListener('change', applyTheme)
    const f = (e) => loadObjects(e.detail.id, e.detail.db)
    addEventListener('schema-changed', f)
    const tour = (e) => startTour(e.detail.id, e.detail.open)
    addEventListener('tour', tour)
    const off = getCurrentWindow().onCloseRequested(async (e) => { await Promise.race([saveDrafts(), new Promise((r) => setTimeout(r, 1500))]); if (!(await confirmPending(S.tabs)) || !(await confirmJobs())) return e.preventDefault(); await Promise.race([Promise.all(S.tabs.filter((t) => t.kind === 'simulate').map((t) => call('sim_end', { tab: t.id }).catch(() => {}))), new Promise((r) => setTimeout(r, 8000))]); await leaveWindow().catch(() => {}) }) // si no da tiempo, la copia se borra al volver a abrir
    // Un .sql o un proyecto soltado sobre la ventana
    const drop = getCurrentWebview().onDragDropEvent(({ payload: p }) => { const f = p.type === 'drop' && p.paths.find((x) => /\.(sql|txt|beavon)$/i.test(x)); if (f && !S.dialog) openPath(f) })
    return () => { unlink(); drop.then((u) => u()); off.then((u) => u()); removeEventListener('schema-changed', f); removeEventListener('tour', tour) }
  }, [])
  // Con varias ventanas, el título dice qué hay en cada una
  const top = current(), name = top ? `${title(top)} - Beavon` : 'Beavon'
  useEffect(() => { getCurrentWindow().setTitle(name).catch(() => {}) }, [name])
  // Al rato de estar en una pantalla: pasar de largo no cuenta
  useEffect(() => { const x = setTimeout(() => offer(top?.kind), 1500); return () => clearTimeout(x) }, [top?.kind])
  useKey((e) => {
    // Son las teclas de recargar del navegador: se perderían las pestañas y lo que no esté guardado
    if (e.key === 'F5' || (e.ctrlKey && e.key.toLowerCase() === 'r')) e.preventDefault()
    if (e.key === 'F1' && !S.dialog && !S.palette) { e.preventDefault(); return ask('settings', { page: 'help' }) }
    if (!(e.ctrlKey || e.metaKey) || S.dialog || S.tour) return
    const k = e.key.toLowerCase()
    if (k === 'n' && e.shiftKey && !e.target.closest(".grid")) newWindow()
    else if (k === 'f' && e.shiftKey) { const t = current(), id = t?.conn ?? Object.keys(S.open)[0]; if (id && S.open[id]) huntIn(id, t?.db || (conn(id).engine === 'sqlite' ? 'main' : conn(id).database || S.open[id].dbs[0])) }
    else if (k === 'k') set({ palette: !S.palette })
    else if (k === 't') newSql()
    else if (k === 'o') openSqlFile()
    else if (k === 'b') toggleSide()
    else if (k === ',') ask('settings')
    else if (k === 'w') S.active && closeTab(S.active)
    else if (k === 'tab' && S.tabs.length) { const i = S.tabs.findIndex((t) => t.id === S.active); set({ active: S.tabs[(i + (e.shiftKey ? -1 : 1) + S.tabs.length) % S.tabs.length].id }) }
    else return
    e.preventDefault()
  }, [])
  return (
    <div class="app" onContextMenu={(e) => { if (!e.target.closest('input, textarea, .cm, pre')) e.preventDefault() }}>
      <Topbar />
      <div class="work">
      <Sidebar />
      {S.side && <Resizer label="Ancho de la barra lateral" value={S.sideWidth} min={210} max={() => Math.min(480, innerWidth - 420)} onReset={() => { set({ sideWidth: 272 }); persist('sideWidth', 272) }} onChange={(w) => { set({ sideWidth: w }); persist('sideWidth', w) }} />}
      <main>
        {S.tabs.length > 0 && <Tabs />}
        {S.active && <EnvBar tab={S.tabs.find((t) => t.id === S.active)} />}
        {!S.active && <Home />}
        <Views />
        <OutputPanel />
      </main>
      </div>
      {S.dialog && <Dialog key={S.dialog} dialog={S.dialog} />}
      {S.palette && <Palette />}
      {S.menu && <Menu menu={S.menu} />}
      <Toasts />
      {S.tour && <Tour key={S.tour} id={S.tour} />}
      <Tips />
    </div>
  )
}
applyTheme()
render(<App />, document.getElementById('app'))
