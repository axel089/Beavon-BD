import { useEffect, useState } from 'preact/hooks'
import { KeyRound, Plus, RefreshCw, Search, ShieldCheck, Trash2, User, Users } from 'lucide-preact'
import { ask, call, conn, locked, toast } from './store.js'
import { Btn, Check, Field, Help, IconBtn, Modal, Select, Switch } from './ui.jsx'
import { Skeleton } from './table.jsx'
import { plural } from './values.js'

const LEVELS = [
  ['none', 'Sin acceso'], ['read', 'Solo leer', { note: 'ver los datos' }], ['write', 'Leer y escribir', { note: 'también cambiar filas' }], ['full', 'Control total', { note: 'también cambiar tablas' }],
]
const HOSTS = [['%', 'Cualquier equipo'], ['localhost', 'Solo desde el servidor']]
const same = (a, b) => a?.name === b?.name && a?.host === b?.host
const from = (h) => (h === '%' ? 'desde cualquier equipo' : h === 'localhost' ? 'solo desde el servidor' : h && `desde ${h}`)

export function UsersTab({ tab }) {
  const { conn: id } = tab
  const c = conn(id), my = c.engine === 'mysql', rw = !locked(id)
  const [list, setList] = useState(null)
  const [error, setError] = useState(null)
  const [pick, setPick] = useState(null) // { name, host }
  const [access, setAccess] = useState(null)
  const [q, setQ] = useState('')
  const load = async (go) => {
    try {
      const l = await call('users', { id })
      setList(l)
      setError(null)
      setPick((p) => { const w = go ?? p, x = l.find((u) => same(u, w)) ?? l.find((u) => u.me) ?? l[0]; return x ? { name: x.name, host: x.host } : null })
    } catch (e) { setError(String(e)) }
  }
  const u = list?.find((x) => same(x, pick))
  const read = async (w = pick) => {
    try { const a = await call('user_access', { id, user: w }); setPick((p) => { if (same(p, w)) setAccess(a); return p }) } catch (e) { toast(e, 'error') }
  }
  useEffect(() => { load() }, [])
  useEffect(() => { setAccess(null); if (u && !u.admin) read() }, [pick?.name, pick?.host, u?.admin])

  /** Enseña el SQL, con la contraseña tapada, y lo aplica si se acepta. */
  const act = async (a, o) => {
    try {
      const sql = await call('user_plan', { id, act: a })
      if (!sql.length) return toast('Ya estaba así.')
      return await ask('sql', { id, ...o, sql, run: () => call('user_apply', { id, act: a }) })
    } catch (e) { toast(e, 'error') }
  }
  const create = async () => {
    const r = await ask('user', { my })
    if (!r) return
    const user = { name: r.name, host: my ? r.host : '' }
    if (await act({ op: 'create', user, password: r.password, admin: r.admin }, { title: `Crear ${r.name}`, action: 'Crear usuario' })) { toast(r.admin ? 'Usuario creado.' : 'Usuario creado. Elige ahora a qué bases de datos puede entrar.'); load(user) }
  }
  const level = async (a, l) => {
    const name = LEVELS.find(([k]) => k === l)[1]
    if (!(await act({ op: 'access', user: pick, db: a.db, level: l }, { title: `${name} en ${a.db} para ${pick.name}`, action: 'Cambiar permiso' }))) return
    await read()
    toast('Permiso cambiado.')
  }
  const hits = list?.filter((x) => x.name.toLowerCase().includes(q.toLowerCase()))
  if (error) return <div class="fail"><h2>No se pueden ver los usuarios</h2><p>{error}</p><Btn icon={RefreshCw} onClick={() => load()}>Reintentar</Btn></div>
  if (!list) return <div class="tabbody"><Skeleton /></div>
  return (
    <div class="tabbody users">
      <aside>
        <div class="bar"><div class="search"><Search size={15} strokeWidth={1.75} /><input type="search" placeholder="Filtrar usuarios" aria-label="Filtrar usuarios" value={q} onInput={(e) => setQ(e.currentTarget.value)} /></div>
          <IconBtn icon={RefreshCw} label="Actualizar" onClick={() => { load(); if (u && !u.admin) read() }} /><IconBtn icon={Plus} label="Nuevo usuario" disabled={!rw} onClick={create} /></div>
        <ul>{hits.map((x) => (
          <li key={`${x.name}@${x.host}`}><button type="button" aria-current={same(x, pick) || undefined} onClick={() => setPick({ name: x.name, host: x.host })}>{x.admin ? <ShieldCheck size={16} strokeWidth={1.75} /> : x.login ? <User size={16} strokeWidth={1.75} /> : <Users size={16} strokeWidth={1.75} />}<span>{x.name || '(anónimo)'}{my && <small>{x.host}</small>}</span>{x.me && <i class="tag">Tú</i>}</button></li>
        ))}{!hits.length && <li class="hint">Nadie se llama así.</li>}</ul>
      </aside>
      {u && <div class="pane dbview">
        <header>
          <div><h1>{u.name || '(anónimo)'}<Help id="users" /></h1><p class="dim">{[u.login ? 'Usuario' : 'Rol sin inicio de sesión', from(u.host), u.note].filter(Boolean).join(', ')}</p></div><span class="grow" />
          {rw && u.login && <Btn icon={KeyRound} onClick={async () => { const p = await ask('newpass', { name: u.name }); if (p && (await act({ op: 'password', user: pick, password: p }, { title: `Contraseña de ${u.name}`, action: 'Cambiar contraseña', note: u.me && 'Es el usuario de esta conexión: después tendrás que poner la contraseña nueva en «Editar conexión».' }))) toast('Contraseña cambiada.') }}>Contraseña</Btn>}
          {rw && !u.me && <Btn icon={Trash2} onClick={async () => { if (await act({ op: 'drop', user: pick }, { title: `Eliminar ${u.name}`, action: 'Eliminar usuario', danger: true, note: c.engine === 'postgres' && 'Las tablas que sean suyas pasan a tu usuario; no se borra ningún dato.' })) { toast('Usuario eliminado.'); load() } }}>Eliminar</Btn>}
        </header>
        <div class="setting adm"><div><b>Administrador</b><p>Puede hacer todo en todas las bases de datos, también crear usuarios.</p></div>
          <Switch label="Administrador" checked={u.admin} disabled={!rw || u.me} title={u.me ? 'No puedes quitarte el permiso a ti mismo' : undefined} onChange={async (on) => { if (await act({ op: 'admin', user: pick, on }, { title: on ? `Hacer administrador a ${u.name}` : `Quitar de administrador a ${u.name}`, action: on ? 'Hacer administrador' : 'Quitar' })) load() }} /></div>
        {u.admin ? null : !access ? <Skeleton /> : !access.length ? <p class="dim">El servidor no tiene bases de datos todavía.</p> : <>
          <h2 class="sub">Permisos en cada base de datos</h2>
          <table class="plain lv"><tbody>{access.map((a) => (
            <tr key={a.db}><td><b>{a.db}</b>{a.note && <small>{a.note}</small>}</td>
              <td><Select label={`Permiso en ${a.db}`} value={a.level} disabled={!rw} onChange={(l) => level(a, l)} items={a.level === 'custom' ? [['custom', 'Personalizado', { disabled: true }], ...LEVELS] : LEVELS} /></td></tr>
          ))}</tbody></table>
          <p class="dim">{plural(access.filter((a) => a.level !== 'none').length, 'base de datos accesible', 'bases de datos accesibles')} de {access.length}. Antes de aplicar cada cambio verás el SQL.</p></>}
      </div>}
    </div>
  )
}

function Pass({ value, onChange, again, setAgain }) {
  const [see, setSee] = useState(false)
  return (
    <><div class="cols"><Field label="Contraseña"><input type={see ? 'text' : 'password'} autocomplete="new-password" value={value} onInput={(e) => onChange(e.currentTarget.value)} /></Field>
      <Field label="Repítela" hint={again && again !== value ? 'No coinciden.' : undefined}><input type={see ? 'text' : 'password'} autocomplete="new-password" value={again} onInput={(e) => setAgain(e.currentTarget.value)} /></Field></div>
      <Check checked={see} onChange={setSee}>Mostrar contraseña</Check></>
  )
}

export function UserDialog({ my, done }) {
  const [v, setV] = useState({ name: '', host: '%', password: '', admin: false })
  const [again, setAgain] = useState('')
  const up = (p) => setV({ ...v, ...p })
  const ok = v.name.trim() && v.password && v.password === again
  return (
    <Modal help="users" title="Nuevo usuario" onClose={() => done()} onSubmit={() => ok && done({ ...v, name: v.name.trim() })} foot={<><Btn onClick={() => done()}>Cancelar</Btn><Btn kind="pri" type="submit" disabled={!ok}>Revisar SQL</Btn></>}>
      <Field label="Nombre"><input value={v.name} spellcheck={false} autocomplete="off" onInput={(e) => up({ name: e.currentTarget.value })} /></Field>
      <Pass value={v.password} onChange={(password) => up({ password })} again={again} setAgain={setAgain} />
      {my && <Field label="Puede entrar desde"><Select value={v.host} onChange={(host) => up({ host })} items={HOSTS} /></Field>}
      <Check checked={v.admin} onChange={(admin) => up({ admin })}>Es administrador de todo el servidor</Check>
      {!v.admin && <p class="dim">Al crearlo no puede entrar en ninguna base de datos: se elige después, una a una.</p>}
    </Modal>
  )
}
export function PassDialog({ name, done }) {
  const [p, setP] = useState('')
  const [again, setAgain] = useState('')
  const ok = p && p === again
  return <Modal title={`Contraseña de ${name}`} onClose={() => done()} onSubmit={() => ok && done(p)} foot={<><Btn onClick={() => done()}>Cancelar</Btn><Btn kind="pri" type="submit" disabled={!ok}>Revisar SQL</Btn></>}><Pass value={p} onChange={setP} again={again} setAgain={setAgain} /></Modal>
}
