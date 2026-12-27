import { useState } from 'preact/hooks'
import {
  Activity, ChevronRight, CircleQuestionMark, ChevronsUpDown, Database, DatabaseZap, Ellipsis, Eye, FileCode2, FileDown, FlaskConical, GitCompareArrows, FileUp, History, House, Keyboard, LogOut, Monitor, Moon, PanelLeft, Pencil, Plus, RefreshCw, RotateCcw, Search, Settings, SquareTerminal, Sun, SunMoon,
  Table2, TableProperties, Trash2, Copy, CopyPlus, Eraser, ListPlus, TextCursorInput, TextSearch, UserRoundCog, Workflow,
} from 'lucide-preact'
import { S, ask, call, change, closeTab, compareWith, connect, conn, disconnect, expand, keepTab, kindOf, label, loadConns, loadObjects, locked, newSql, openMenu, openTab, openTable, persist, refresh, reloadDbs, set, setTheme, toast, toggleConn, share } from './store.js'
import { EnvTag } from './env.jsx'
import { resetAuto } from './autodialog.jsx'
import { exportData, importCsv, openSqlFile } from './files.js'
import logo from './logo.png'
import { NAME } from './brand.js'
import { ProjectTree, SideHead, projectItem } from './projects.jsx'
import { simulateWith } from './simulate.jsx'
import { JobsButton } from './jobspop.jsx'
import { Programs, createMenu, editView } from './programs.jsx'
import { careMenu } from './server.jsx'
import { huntIn } from './hunt.jsx'
import { IconBtn } from './ui.jsx'
import { Filters, FindTree, NO_FILTER, termsOf } from './finder.jsx'
import { size } from './values.js'

export const ENGINES = { mysql: 'MySQL', postgres: 'PostgreSQL', sqlite: 'SQLite', isar: 'Isar' }
const MARK = { mysql: 'My', postgres: 'Pg', sqlite: 'Li', isar: 'Is' }
export const Badge = ({ engine }) => <span class={`badge ${engine}`} aria-label={ENGINES[engine]}>{MARK[engine]}</span>

export async function editConn(c, note) {
  const saved = await ask('conn', { conn: c, note })
  if (!saved) return
  await loadConns()
  share()
  if (saved.connect) {
    if (S.open[saved.id] && !(await disconnect(saved.id))) return
    connect(saved.id, saved.password, false, saved.sshSecret)
  }
  if (!c && S.project) toast('Conexión guardada. Añade sus bases de datos al proyecto para verlas en la barra.')
  return saved
}

async function renameConn(c) {
  const name = await ask('prompt', { title: 'Cambiar nombre', label: 'Nombre de la conexión', value: c.name, action: 'Cambiar nombre' })
  if (!name || name === c.name) return
  try { await call('save_connection', { config: { ...c, name } }) } catch (e) { toast(e, 'error') } // sin contraseñas: se mantienen las guardadas
  loadConns().then(share)
}

export async function removeConn(c) {
  const ok = await ask('confirm', { title: `Quitar «${c.name}»`, text: 'Se borran sus datos de conexión y la contraseña guardada. Las bases de datos no se tocan.', action: 'Quitar conexión', danger: true })
  if (!ok || (S.open[c.id] && !(await disconnect(c.id)))) return
  try { await call('delete_connection', { id: c.id }) } catch (e) { toast(e, 'error') }
  loadConns().then(share)
}

/** Opción de menú que escribe: en solo lectura queda desactivada y dice por qué. En Isar no existe. */
export const writes = (id, m) => (conn(id)?.isar ? null : locked(id) ? { ...m, disabled: true, hint: 'Solo lectura' } : m)

const drop = async (id, db, o) => {
  const table = { db, schema: o.schema, name: o.name }
  const what = o.view ? 'la vista' : 'la tabla'
  const ok = await change(id, db, { op: 'drop_table', table, view: o.view, materialized: o.note === 'materializada' }, { title: `Eliminar ${what} ${o.name}`, action: 'Eliminar', danger: true })
  if (ok) S.tabs.filter((t) => t.kind === 'table' && t.conn === id && t.db === db && t.schema === o.schema && t.name === o.name).forEach((t) => closeTab(t.id))
}

export const tableMenu = (id, db, o) => {
  const table = { db, schema: o.schema, name: o.name }
  return [
    { icon: Table2, text: 'Abrir', run: () => openTable(id, db, o) },
    { icon: SquareTerminal, text: 'Consultar', run: () => newSql(id, db, `SELECT *\nFROM ${quote(id, o)}\nLIMIT 100;`) },
    { icon: Copy, text: 'Copiar nombre', run: () => navigator.clipboard.writeText(o.name) },
    o.view && { icon: Pencil, text: locked(id) ? 'Ver código' : 'Editar código', run: () => editView(id, db, o) },
    '-',
    !o.view && { icon: History, text: 'Versiones de la estructura', run: () => openTab({ kind: 'versions', conn: id, db, schema: o.schema, name: o.name }) },
    { icon: FileUp, text: 'Exportar o copiar…', run: () => exportData(id, db, { only: [o] }) },
    !o.view && writes(id, { icon: FileDown, text: 'Importar CSV…', run: () => importCsv(id, table) }),
    '-',
    !o.view && writes(id, { icon: TextCursorInput, text: 'Cambiar nombre…', run: async () => {
      const to = await ask('prompt', { title: 'Cambiar nombre', label: 'Nombre nuevo', value: o.name, action: 'Continuar' })
      if (to && to !== o.name && (await change(id, db, { op: 'rename_table', table, to }, { title: `Cambiar nombre de ${o.name}`, action: 'Cambiar nombre' })))
        S.tabs.filter((t) => t.kind === 'table' && t.conn === id && t.db === db && t.name === o.name).forEach((t) => closeTab(t.id))
    } }),
    !o.view && writes(id, { icon: CopyPlus, text: 'Duplicar…', run: () => duplicate(id, db, o) }),
    !o.view && careMenu(id, db, o),
    // En SQLite depende de cómo se creó la tabla: se ofrece en Estructura, solo si procede
    !o.view && conn(id).engine !== 'sqlite' && writes(id, { icon: RotateCcw, text: 'Reiniciar autoincremental…', run: () => resetAuto(id, table) }),
    !o.view && writes(id, { icon: Eraser, text: 'Vaciar…', danger: true, run: async () => {
      if (await change(id, db, { op: 'truncate', table }, { title: `Vaciar ${o.name}`, action: 'Borrar todas las filas', danger: true })) dispatchEvent(new CustomEvent('reload-table', { detail: { id, ...table } }))
    } }),
    writes(id, { icon: Trash2, text: 'Eliminar…', danger: true, run: () => drop(id, db, o) }),
  ].filter(Boolean)
}

async function duplicate(id, db, o) {
  const taken = new Set((S.open[id].objects[db] ?? []).filter((x) => x.schema === o.schema).map((x) => x.name))
  let name = `${o.name}_copia`
  for (let n = 2; taken.has(name); n++) name = `${o.name}_copia${n}`
  const r = await ask('duplicate', { name, from: o.name, taken })
  if (r && (await change(id, db, { op: 'copy_table', table: { db, schema: o.schema, name: o.name }, to: r.name, rows: r.rows }, { title: `Duplicar ${o.name}`, action: 'Duplicar' }))) openTable(id, db, { ...o, name: r.name })
}

export function quote(id, o) {
  const q = conn(id).engine === 'mysql' ? '`' : '"'
  const one = (s) => (/^[a-z_][a-z0-9_]*$/.test(s) ? s : q + s.replaceAll(q, q + q) + q)
  return o.schema && o.schema !== 'public' ? `${one(o.schema)}.${one(o.name)}` : one(o.name)
}

export const dbMenu = (id, db) => [
  { icon: TableProperties, text: 'Ver tablas', run: () => openTab({ kind: 'db', conn: id, db }) },
  { icon: Workflow, text: 'Diagrama UML', run: () => openTab({ kind: 'diagram', conn: id, db }) },
  { icon: GitCompareArrows, text: 'Comparar con otra base de datos…', run: () => compareWith(id, db) },
  { icon: History, text: 'Versiones de la estructura', run: () => openTab({ kind: 'versions', conn: id, db }) },
  !conn(id).isar && { icon: FlaskConical, text: 'Simular cambios…', run: () => simulateWith(id, db) },
  projectItem(id, db),
  '-',
  { icon: SquareTerminal, text: 'Nueva consulta', run: () => newSql(id, db) },
  { icon: TextSearch, text: 'Buscar en toda la base de datos', run: () => huntIn(id, db) },
  writes(id, { icon: Plus, text: 'Nueva tabla…', run: () => newTable(id, db) }),
  writes(id, { icon: ListPlus, text: 'Nuevo', items: createMenu(id, db) }),
  '-',
  { icon: FileUp, text: 'Exportar o copiar…', run: () => exportData(id, db) },
  !conn(id).isar && { icon: FileCode2, text: 'Importar o abrir archivo SQL…', run: () => openSqlFile({ id, db }) },
  '-',
  careMenu(id, db),
  { icon: RefreshCw, text: 'Actualizar', run: () => refresh(id, () => loadObjects(id, db)) },
  conn(id).engine !== 'sqlite' && writes(id, { icon: Trash2, text: 'Eliminar base de datos…', danger: true, run: async () => {
    if (!(await change(id, '', { op: 'drop_db', name: db }, { title: `Eliminar la base de datos ${db}`, action: 'Eliminar base de datos', danger: true, type: db }))) return
    S.tabs.filter((t) => t.conn === id && t.db === db).forEach((t) => closeTab(t.id))
    reloadDbs(id)
  } }),
].filter(Boolean)

export async function newTable(id, db, show = true) {
  if (locked(id)) return toast(`${locked(id)} y no admite cambios.`)
  const schemas = [...new Set((S.open[id].objects[db] ?? []).map((o) => o.schema))]
  const table = await ask('table', { id, db, schemas })
  if (table && show) openTable(id, db, { ...table, view: false })
  return table
}

export const connMenu = (c) => {
  const on = S.open[c.id]
  return [
    on && { icon: SquareTerminal, text: 'Nueva consulta', run: () => newSql(c.id) },
    ...(on && c.engine === 'sqlite' ? dbMenu(c.id, 'main').filter((m) => m !== '-' && !['Nueva consulta', 'Actualizar'].includes(m.text)) : []),
    !on && c.engine === 'sqlite' && projectItem(c.id, 'main'),
    on && c.engine !== 'sqlite' && writes(c.id, { icon: Plus, text: 'Nueva base de datos…', run: async () => {
      const name = await ask('prompt', { title: 'Nueva base de datos', label: 'Nombre', action: 'Continuar' })
      if (name && (await change(c.id, '', { op: 'create_db', name }, { title: `Crear la base de datos ${name}`, action: 'Crear' }))) reloadDbs(c.id)
    } }),
    c.engine !== 'sqlite' && { icon: FileCode2, text: 'Importar base de datos desde archivo SQL…', run: () => openSqlFile({ id: c.id, db: '' }) },
    on && c.engine !== 'sqlite' && { icon: FileUp, text: 'Exportar bases de datos…', run: () => exportData(c.id, '') },
    on && c.engine !== 'sqlite' && '-',
    on && c.engine !== 'sqlite' && { icon: Activity, text: 'Procesos del servidor', run: () => openTab({ kind: 'procs', conn: c.id }) },
    on && c.engine !== 'sqlite' && { icon: UserRoundCog, text: 'Usuarios y permisos', run: () => openTab({ kind: 'users', conn: c.id }) },
    on && c.engine !== 'sqlite' && '-',
    on && { icon: RefreshCw, text: 'Actualizar', run: () => refresh(c.id, async () => { await reloadDbs(c.id); Object.keys(S.open[c.id]?.objects ?? {}).forEach((d) => loadObjects(c.id, d)) }) },
    on && '-',
    { icon: TextCursorInput, text: 'Cambiar nombre…', run: () => renameConn(c) },
    { icon: Pencil, text: 'Editar conexión…', run: () => editConn(c) },
    on ? { icon: LogOut, text: 'Desconectar', run: () => disconnect(c.id) } : { icon: DatabaseZap, text: 'Conectar', run: () => connect(c.id) },
    { icon: Trash2, text: 'Quitar…', danger: true, run: () => removeConn(c) },
  ].filter(Boolean)
}

/** Fila del árbol: el botón principal y, al pasar, el de opciones. */
export function Row({ depth, group, icon, text, shown, bytes, tip, tag, online, open, onClick, onDblClick, onToggle, menu, active, busy }) {
  return (
    <div class={`node d${depth} ${group ? 'group' : ''} ${active ? 'active' : ''}`} onContextMenu={(e) => openMenu(e, menu())}>
      <button type="button" class="main" onClick={onClick} onDblClick={onDblClick} aria-expanded={open} aria-current={active || undefined} title={tip ?? text}
        onKeyDown={(e) => {
          const all = [...document.querySelectorAll('.tree .main')]
          const i = all.indexOf(e.currentTarget)
          if (e.key === 'ArrowDown') all[i + 1]?.focus()
          else if (e.key === 'ArrowUp') all[i - 1]?.focus()
          else if (e.key === 'ArrowRight' && open === false) (onToggle ?? onClick)()
          else if (e.key === 'ArrowLeft' && open) (onToggle ?? onClick)()
          else return
          e.preventDefault()
        }}>
        {open !== undefined && <ChevronRight size={14} class={`chev ${open ? 'open' : ''}`} onClick={onToggle && ((e) => { e.stopPropagation(); onToggle() })} />}
        {busy ? <span class="spin" /> : icon}
        <span class="t">{shown ?? text}</span>{tag}
        {online && <i class="online" title="Conectada" />}
        {bytes != null && <small class="kb">{size(bytes)}</small>}
      </button>
      <IconBtn icon={Ellipsis} label={`Opciones de ${text}`} size={15} onClick={(e) => openMenu(e, menu())} />
    </div>
  )
}

export function Objects({ id, db, depth }) {
  const list = S.open[id].objects[db]
  const cur = S.tabs.find((t) => t.id === S.active)
  if (!list) return <div class={`skel d${depth}`}><i /><i /><i /></div>
  return (<>
    {!list.length && <p class={`hint d${depth}`}>Sin tablas todavía</p>}
    {list.map((o) => (
    <Row key={`${o.schema}.${o.name}`} depth={depth} text={label(o)} bytes={o.bytes} icon={o.view ? <Eye size={15} strokeWidth={1.75} /> : <Table2 size={15} strokeWidth={1.75} />}
      active={cur?.kind === 'table' && cur.conn === id && cur.db === db && cur.schema === o.schema && cur.name === o.name}
      onClick={() => openTable(id, db, o)} onDblClick={() => keepTab()} menu={() => tableMenu(id, db, o)} />
    ))}
    <Programs id={id} db={db} depth={depth} />
  </>)
}

/** Lo que ocupa una base de datos o, sin `db`, la conexión entera. */
export function sizeOf(id, db) {
  const o = S.open[id]
  if (!o) return 0
  if (db) return o.dbSize[db] ?? (o.objects[db] ?? []).reduce((n, x) => n + (x.bytes ?? 0), 0)
  return (conn(id).engine === 'sqlite' ? ['main'] : o.dbs).reduce((n, d) => n + sizeOf(id, d), 0)
}

function Conn({ c }) {
  const o = S.open[c.id]
  const cur = S.tabs.find((t) => t.id === S.active)
  const lite = c.engine === 'sqlite'
  return (
    <>
      <Row depth={0} icon={<Badge engine={kindOf(c)} />} text={c.name} tag={<EnvTag c={c} />} bytes={sizeOf(c.id) || null} online={!!o} open={o ? o.shown : undefined} busy={S.busy[c.id]}
        onClick={() => (o ? toggleConn(c.id) : S.busy[c.id] || connect(c.id))} menu={() => connMenu(c)} />
      {o?.shown && <div class="kids"><div>{lite ? <Objects id={c.id} db="main" depth={1} /> : o.dbs.map((db) => (
        <div key={db}>
          <Row depth={1} icon={<Database size={15} strokeWidth={1.75} />} text={db} bytes={sizeOf(c.id, db) || null} open={!!o.expanded[db]}
            active={cur?.kind === 'db' && cur.conn === c.id && cur.db === db}
            onClick={() => { openTab({ kind: 'db', conn: c.id, db }); if (!o.expanded[db]) expand(c.id, db, true) }}
            onToggle={() => expand(c.id, db, !o.expanded[db])} menu={() => dbMenu(c.id, db)} />
          {o.expanded[db] && <div class="kids"><div><Objects id={c.id} db={db} depth={2} /></div></div>}
        </div>
      ))}</div></div>}
    </>
  )
}

const THEMES = [['system', 'Como el sistema', Monitor], ['light', 'Claro', Sun], ['dark', 'Oscuro', Moon]]

export function toggleSide() {
  set({ side: !S.side })
  persist('side', S.side)
}

const appMenu = () => [
  { icon: Settings, text: 'Configuración', hint: 'Ctrl ,', run: () => ask('settings') },
  { icon: SunMoon, text: 'Apariencia', items: THEMES.map(([v, text, icon]) => ({ icon, text, check: S.theme === v, run: () => setTheme(v) })) },
  { icon: CircleQuestionMark, text: 'Ayuda', hint: 'F1', run: () => ask('settings', { page: 'help' }) },
  { icon: Keyboard, text: 'Atajos de teclado', run: () => ask('settings', { page: 'keys' }) },
]

/** Barra superior de la ventana. En ventana estrecha quedan los iconos, con su nombre en el globo. */
export function Topbar() {
  const act = (I, text, keys, onClick, p) => <button type="button" aria-label={text} title={keys ? `${text} (${keys})` : text} onClick={onClick} {...p}><I size={16} strokeWidth={1.75} /><span>{text}</span></button>
  return (
    <header class="topbar">
      <IconBtn icon={PanelLeft} label={`${S.side ? 'Ocultar' : 'Mostrar'} barra lateral (Ctrl + B)`} aria-expanded={S.side} onClick={toggleSide} />
      <div class="brand"><Logo size={22} /><b>{NAME}</b></div>
      <nav class="acts" aria-label="Acciones">
        {act(House, 'Inicio', '', () => set({ active: null }), { 'aria-current': !S.active || undefined })}
        {act(Plus, 'Nueva conexión', '', () => editConn())}
        {act(SquareTerminal, 'Nueva consulta', 'Ctrl + T', () => newSql(), { disabled: !Object.keys(S.open).length })}
        {act(FileCode2, 'Archivo SQL', 'Ctrl + O', () => openSqlFile(), { disabled: !S.conns.length })}
        {act(GitCompareArrows, 'Comparar BD', '', () => compareWith(), { disabled: !S.conns.length })}
        {act(FlaskConical, 'Nueva simulación', '', () => ask('simulate'), { disabled: !S.conns.length })}
        <button type="button" class="finder" onClick={() => set({ palette: true })}><Search size={15} strokeWidth={1.75} /><span>Buscar</span><kbd>Ctrl K</kbd></button>
      </nav>
      <JobsButton />
    </header>
  )
}

export function Sidebar() {
  const [filter, setFilter] = useState(NO_FILTER)
  const by = termsOf(filter), on = by.base.length > 0 || by.table.length > 0
  return (
    <nav class={`side ${S.side ? '' : 'shut'}`} inert={!S.side} style={{ width: `${S.sideWidth}px`, marginLeft: S.side ? '0px' : `${-S.sideWidth}px` }} aria-label={S.project ? `Proyecto ${S.project.name}` : 'Conexiones'}>
      <SideHead />
      {(S.project || S.conns.length > 0) && <Filters value={filter} onChange={setFilter} onLeave={() => document.querySelector('.tree .main')?.focus()} />}
      <div class="tree">
        {on ? <FindTree filter={filter} /> : S.project ? <ProjectTree /> : S.conns.map((c) => <Conn key={c.id} c={c} />)}
        {!on && !S.project && !S.conns.length && <p class="hint d0">Aquí aparecerán tus servidores y archivos.</p>}
      </div>
      <div class="sfoot">
        <button type="button" aria-haspopup="menu" aria-expanded={!!S.menu?.app} onClick={(e) => openMenu(e, appMenu(), { app: true })}><Settings size={16} strokeWidth={1.75} /><span>Ajustes</span><ChevronsUpDown size={15} /></button>
      </div>
    </nav>
  )
}

export const Logo = ({ size = 22 }) => <img class="logo" src={logo} width={size} height={size} alt="" draggable={false} />
