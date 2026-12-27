import { useState } from 'preact/hooks'
import { ArrowLeft, DatabaseZap, FolderKanban, FolderMinus, FolderOpen, FolderPlus, Link, Pin, PinOff, Plus, SquareArrowOutUpRight, TextCursorInput, Unplug, X } from 'lucide-preact'
import { S, ask, call, conn, connect, expand, kindOf, openMenu, openTab, set, toast, share } from './store.js'
import { Badge, Logo, Objects, Row, connMenu, dbMenu, editConn, sizeOf } from './sidebar.jsx'
import { pickOpen, pickSave } from './files.js'
import { EnvTag } from './env.jsx'
import { Btn, Check, Field, Help, IconBtn, Modal } from './ui.jsx'
import './projects.css'

const safe = (f) => async (...a) => { try { return await f(...a) } catch (e) { toast(e, 'error') } }

export const loadProjects = safe(async () => set({ projects: await call('projects') }))

export const openProject = safe(async (path) => {
  path ??= await pickOpen('Proyecto de Beavon', 'beavon')
  if (!path) return
  set({ project: await call('project_open', { path }), active: null })
  loadProjects()
})
export const closeProject = () => set({ project: null })

/** Cambia un proyecto, abierto o no. `add`: [conexión, base]. */
const edit = safe(async (path, change) => {
  const p = await call('project_edit', { path, name: null, add: [], remove: [], ...change })
  if (S.project?.path === p.path) set({ project: p })
  loadProjects()
  share()
  return p
})

/** Elige bases para un proyecto. Conectar puede pedir la contraseña en el sitio de este diálogo: después se vuelve a abrir con lo ya elegido. */
async function choose(props) {
  for (;;) {
    const r = await ask('project', props)
    if (!r?.connect) return r
    await connect(r.connect, null, true)
    props = { ...props, ...r }
  }
}
export async function newProject(sel = []) {
  const p = await choose({ sel })
  if (!p) return
  set({ project: p, active: null })
  loadProjects()
}
async function addBases() {
  const p = await choose({ project: S.project, sel: [] })
  if (p) set({ project: p })
}

const rename = async () => {
  const { path, name: value } = S.project
  const name = await ask('prompt', { title: 'Cambiar nombre', label: 'Nombre del proyecto', value, action: 'Cambiar nombre' })
  if (name && name !== value) edit(path, { name })
}
const forget = safe(async (path) => {
  await call('project_forget', { path })
  if (S.project?.path === path) closeProject()
  toast(S.projects.find((p) => p.path === path)?.error ? 'Quitado de la lista.' : `Quitado de la lista. El archivo sigue en ${path}`)
  loadProjects()
  share()
})
const pin = safe(async (p) => { await call('project_pin', { path: p.path, on: !p.pinned }); loadProjects(); share() })
const pinItem = (p) => ({ icon: p.pinned ? PinOff : Pin, text: p.pinned ? 'Dejar de fijar' : 'Fijar arriba y en la barra de tareas', run: () => pin(p) })
const shortcut = safe(async () => toast(`Acceso directo: ${await call('project_shortcut', { path: S.project.path })}`))

const projectMenu = () => {
  const here = S.projects.find((p) => p.path === S.project?.path)
  const others = S.projects.filter((p) => p.path !== S.project?.path)
  return [
    ...(S.project ? [
      { icon: Plus, text: 'Añadir bases de datos…', run: addBases },
      { icon: TextCursorInput, text: 'Cambiar nombre…', run: rename },
      { icon: SquareArrowOutUpRight, text: 'Crear acceso directo en el escritorio', run: shortcut },
      ...(here ? [pinItem(here)] : []),
      '-',
      { icon: X, text: 'Cerrar proyecto', run: closeProject },
      { icon: FolderMinus, text: 'Quitar de la lista', run: () => forget(S.project.path) },
      '-',
    ] : []),
    ...others.slice(0, 10).map((p) => ({ icon: p.pinned ? Pin : FolderKanban, text: p.name, run: () => openProject(p.path) })),
    others.length > 0 && '-',
    { icon: FolderPlus, text: 'Nuevo proyecto…', run: () => newProject() },
    { icon: FolderOpen, text: 'Abrir proyecto…', run: () => openProject() },
  ]
}

/** Opción del menú de una base: añadirla a un proyecto o quitarla del abierto. */
export function projectItem(id, db) {
  const here = S.project?.databases.find((i) => i.conn === id && baseOf(i) === db)
  if (here) return { icon: FolderMinus, text: 'Quitar del proyecto', run: () => edit(S.project.path, { remove: [here] }) }
  const add = async (path) => { const p = await edit(path, { add: [[id, db]] }); if (p) toast(`Añadida al proyecto ${p.name}.`) }
  return { icon: FolderPlus, text: 'Añadir a un proyecto', items: [
    ...S.projects.map((p) => ({ icon: FolderKanban, text: p.name, disabled: !!p.error, run: () => add(p.path) })),
    ...(S.projects.length ? ['-'] : []),
    { icon: Plus, text: 'Nuevo proyecto…', run: () => newProject([[id, db]]) },
  ] }
}

const lite = (i) => i.engine === 'sqlite'
const baseOf = (i) => (lite(i) ? 'main' : i.db)
const textOf = (i) => (lite(i) ? (conn(i.conn) ?? i).name : i.db)
const whereOf = (i) => (lite(i) ? i.db : `${i.user}@${i.host}:${i.port}`)

/** Conecta si hace falta y despliega la base de datos `i` ({ conn, engine, db }). */
export async function reach(i, show = true) {
  const id = i.conn, db = baseOf(i)
  if (S.busy[id] || !(await connect(id, null, true))) return
  if (!lite(i) && !S.open[id].dbs.includes(db)) return toast(`La base de datos ${db} no está en ${conn(id).name}.`, 'error')
  if (show) openTab({ kind: 'db', conn: id, db })
  if (!S.open[id].expanded[db]) expand(id, db, true)
}

/** Pasa a la conexión `id` las bases pendientes del mismo servidor que `i`. */
async function relink(i, id) {
  const old = S.project?.databases.filter((x) => !conn(x.conn) && x.id === i.id && x.engine === i.engine && whereOf(x) === whereOf(i)) ?? []
  if (old.length) await edit(S.project.path, { add: old.map((x) => [id, x.db]), remove: old })
}
async function create(i) {
  const { name, engine, host, port, user, db: database } = i
  const saved = await editConn({ name, engine, host, port, user, database, isar: /\.isar$/i.test(database) }, 'Estos datos vienen del archivo del proyecto. Comprueba que el servidor es el tuyo antes de escribir la contraseña.')
  if (saved) relink(i, saved.id) // solo hace falta si se cambió algún dato
}

function menuOf(i) {
  const c = conn(i.conn)
  if (!c) {
    const near = S.conns.filter((x) => x.engine === i.engine)
    return [
      { icon: Plus, text: 'Crear la conexión…', run: () => create(i) },
      near.length > 0 && { icon: Link, text: 'Usar una conexión guardada', items: near.map((x) => ({ icon: <Badge engine={kindOf(x)} />, text: x.name, run: () => relink(i, x.id) })) },
      { icon: FolderMinus, text: 'Quitar del proyecto', run: () => edit(S.project.path, { remove: [i] }) },
    ]
  }
  if (lite(i)) return connMenu(c)
  return [
    ...(S.open[c.id] ? dbMenu(c.id, i.db) : [{ icon: DatabaseZap, text: 'Conectar y abrir', run: () => reach(i) }, projectItem(c.id, i.db)]),
    '-',
    { icon: <Badge engine={kindOf(c)} />, text: c.name, items: connMenu(c) },
  ]
}

function Base({ i }) {
  const c = conn(i.conn), db = baseOf(i)
  const icon = <Badge engine={kindOf(conn(i.conn) ?? i)} />
  if (!c) return <Row depth={0} icon={icon} text={textOf(i)} tag={<small class="from miss">Falta la conexión</small>} onClick={() => create(i)} menu={() => menuOf(i)} />
  const o = S.open[c.id], cur = S.tabs.find((t) => t.id === S.active)
  const on = !!o?.expanded[db]
  return (
    <>
      <Row depth={0} icon={icon} text={textOf(i)} tag={<><EnvTag c={c} />{!lite(i) && <small class="from">{c.name}</small>}</>} online={!!o} bytes={sizeOf(c.id, db) || null} open={on} busy={S.busy[c.id]}
        active={cur?.kind === 'db' && cur.conn === c.id && cur.db === db} onClick={() => reach(i)} onToggle={() => (on ? expand(c.id, db, false) : reach(i, false))} menu={() => menuOf(i)} />
      {on && <div class="kids"><div><Objects id={c.id} db={db} depth={1} /></div></div>}
    </>
  )
}

const keyOf = (i) => `${i.id} ${whereOf(i)} ${i.db}`
export const ProjectTree = () => (S.project.databases.length ? S.project.databases.map((i) => <Base key={keyOf(i)} i={i} />) : <p class="hint d0">Este proyecto no tiene bases de datos todavía.</p>)

/** Cabecera de la barra lateral: conexiones, o el proyecto abierto y cómo salir de él. */
export function SideHead() {
  const p = S.project
  return (
    <>
      <div class="shead"><h2 class={p ? 'pj' : ''} title={p?.path}>{p ? p.name : 'Conexiones'}</h2><Help id={p ? 'projects' : 'conns'} />
        <IconBtn icon={FolderKanban} label={p ? 'Opciones del proyecto' : 'Proyectos'} aria-haspopup="menu" onClick={(e) => openMenu(e, projectMenu())} />
        {p ? <IconBtn icon={Plus} label="Añadir bases de datos al proyecto" onClick={addBases} /> : <IconBtn icon={Plus} label="Añadir conexión" onClick={() => editConn()} />}</div>
      {p && <button type="button" class="pj-back" onClick={closeProject}><ArrowLeft size={15} strokeWidth={1.75} />Todas las conexiones</button>}
    </>
  )
}

/** Inicio con un proyecto abierto. */
export function ProjectHome() {
  const { name, databases } = S.project
  return (
    <div class="home"><div>
      <h1><Logo size={52} />{name}</h1>
      <p>{databases.length ? 'Elige una base de datos para empezar.' : 'Este proyecto no tiene bases de datos todavía. Añade las que quieras de tus conexiones.'}</p>
      {databases.length > 0 && <ul>{databases.map((i) => { const c = conn(i.conn); return (
        <li key={keyOf(i)}><button type="button" disabled={S.busy[i.conn]} onClick={() => (c ? reach(i) : create(i))}>
          <Badge engine={kindOf(conn(i.conn) ?? i)} /><b>{textOf(i)}</b>{c && <EnvTag c={c} />}<span>{lite(i) ? i.db : c?.name ?? whereOf(i)}</span>{!c ? <small class="dim">Falta la conexión</small> : S.busy[c.id] ? <i class="spin" /> : S.open[c.id] && <em>Conectada</em>}</button></li>
      ) })}</ul>}
      <div class="pj-ops"><Btn icon={Plus} kind={databases.length ? '' : 'pri'} onClick={addBases}>Añadir BD</Btn><Btn kind="ghost" icon={ArrowLeft} onClick={closeProject}>Todas las conexiones</Btn></div>
    </div></div>
  )
}

/** Proyectos conocidos, en Inicio. */
export const ProjectList = () => (
  <section class="pjs">
    <h2>Proyectos<Help id="projects" /></h2>
    {S.projects.length > 0 && <ul>{S.projects.map((p) => (
      <li key={p.path} onContextMenu={(e) => openMenu(e, [{ icon: FolderOpen, text: 'Abrir', disabled: !!p.error, run: () => openProject(p.path) }, pinItem(p), '-', { icon: FolderMinus, text: 'Quitar de la lista', run: () => forget(p.path) }])}><button type="button" title={p.error ?? p.path} onClick={() => openProject(p.path)}>{p.error ? <Unplug size={16} strokeWidth={1.75} /> : <FolderKanban size={16} strokeWidth={1.75} />}<b>{p.name}</b><span>{p.error ? 'No se puede leer' : p.path}</span></button>
        <IconBtn icon={Pin} size={14} class={p.pinned ? 'ib pinned' : 'ib'} aria-pressed={p.pinned} label={p.pinned ? `Dejar de fijar ${p.name}` : `Fijar ${p.name}`} onClick={() => pin(p)} />
        <IconBtn icon={X} size={14} label={`Quitar ${p.name} de la lista`} onClick={() => forget(p.path)} /></li>
    ))}</ul>}
    <div class="pj-ops"><Btn icon={FolderPlus} onClick={() => newProject()}>Nuevo proyecto</Btn><Btn icon={FolderOpen} onClick={() => openProject()}>Abrir proyecto</Btn></div>
  </section>
)

/** Crea un proyecto o, con `project`, le añade bases. */
export function ProjectDialog({ project, name: name0 = '', sel: sel0, done }) {
  const [name, setName] = useState(name0)
  const [sel, setSel] = useState(sel0)
  const [state, setState] = useState({})
  const has = (list, id, db) => list.some(([a, b]) => a === id && b === db)
  const inside = (project?.databases ?? []).filter((i) => i.conn).map((i) => [i.conn, baseOf(i)])
  const ready = project ? sel.length > 0 : !!name.trim()
  const one = (id, db, text) => {
    const old = has(inside, id, db)
    return <Check key={db} checked={old || has(sel, id, db)} disabled={old} onChange={(v) => setSel(v ? [...sel, [id, db]] : sel.filter(([a, b]) => a !== id || b !== db))}>{text}</Check>
  }
  const save = async () => {
    if (!ready) return
    setState({ busy: true })
    try {
      const path = project ? project.path : await pickSave(name.trim(), 'beavon')
      if (!path) return setState({})
      done(await (project ? call('project_edit', { path, name: null, add: sel, remove: [] }) : call('project_create', { path, name, add: sel })))
    } catch (e) { setState({ error: String(e) }) }
  }
  return (
    <Modal help="projects" title={project ? `Añadir bases de datos a ${project.name}` : 'Nuevo proyecto'} onClose={() => done()} busy={state.busy} onSubmit={save}
      foot={<><Btn onClick={() => done()} disabled={state.busy}>Cancelar</Btn><Btn kind="pri" type="submit" busy={state.busy} disabled={!ready}>{project ? 'Añadir' : 'Elegir dónde guardarlo'}</Btn></>}>
      {!project && <Field label="Nombre"><input value={name} maxLength={100} onInput={(e) => setName(e.currentTarget.value)} placeholder="Por ejemplo, Tienda" spellcheck={false} /></Field>}
      {S.conns.length ? <div class="field"><span>Bases de datos</span><div class="picks pj-pick">{S.conns.map((c) => {
        const badge = <Badge engine={kindOf(c)} />
        if (c.engine === 'sqlite') return <div key={c.id}>{one(c.id, 'main', <>{badge}{c.name}</>)}</div>
        const dbs = S.open[c.id]?.dbs ?? [...new Set([c.database, ...[...inside, ...sel].filter(([id]) => id === c.id).map(([, db]) => db)])].filter(Boolean)
        return (
          <div key={c.id} role="group" aria-label={c.name}>
            <div class="pj-srv">{badge}<b>{c.name}</b><span class="grow" />{!S.open[c.id] && <Btn kind="ghost" onClick={() => done({ connect: c.id, name, sel })}>Conectar y ver todas</Btn>}</div>
            {dbs.map((db) => one(c.id, db, db))}
          </div>
        )
      })}</div></div> : <p class="note">Todavía no hay conexiones guardadas. Podrás añadir bases de datos al proyecto cuando las crees.</p>}
      {!project && <p class="dim">El archivo guarda qué bases de datos son y en qué servidor están, sin contraseñas.</p>}
      {state.error && <p class="note err" role="alert">{state.error}</p>}
    </Modal>
  )
}
