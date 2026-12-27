import { useState } from 'preact/hooks'
import { FolderOpen, Plus } from 'lucide-preact'
import { save as saveDialog } from '@tauri-apps/plugin-dialog'
import { call, kindOf } from './store.js'
import { pickOpen } from './files.js'
import { ENVS } from './env.jsx'
import { Btn, Check, Field, Modal, Row, Segmented, Select, Switch } from './ui.jsx'

const PORT = { mysql: 3306, postgres: 5432, sqlite: 0 }
const BLANK = { id: '', name: '', engine: 'mysql', host: 'localhost', port: 3306, user: 'root', database: '', ssl: 'prefer', ssl_ca: '', ssl_cert: '', ssl_key: '', ssl_name: '', ssh: null, env: 'none', read_only: false, isar: false, save_password: true }
const TLS = [
  ['prefer', 'Si está disponible, sin verificar', 'Cifra cuando el servidor lo ofrece; si no, sigue sin cifrar. No comprueba quién es el servidor.'],
  ['require', 'Obligatorio, sin verificar', 'Cifra siempre, pero no comprueba quién es el servidor: alguien en medio podría hacerse pasar por él.'],
  ['verify', 'Obligatorio y verificado', 'Cifra siempre y solo conecta si el certificado es válido y está a nombre del servidor.'],
  ['off', 'Desactivado', 'Los datos viajan sin cifrar, salvo que uses un túnel SSH.'],
]

/** Campo con la ruta de un archivo y su botón para elegirlo. */
function FileField({ label, hint, value, onChange, name, ext }) {
  const pick = async () => { const p = await pickOpen(name, ...ext); if (p) onChange(p) }
  return <Field label={label} hint={hint}><div class="join"><input value={value} onInput={(e) => onChange(e.currentTarget.value)} spellcheck={false} /><Btn icon={FolderOpen} onClick={pick}>Elegir</Btn></div></Field>
}

const HostKey = ({ host, type, print }) => (
  <><p>Es la primera vez que se conecta con el servidor SSH <b>{host}</b>. Comprueba que esta huella es la suya; quien lo administra puede dártela.</p>
    <p class="print">{print}<br />{type}</p></>
)

/** `conn` sin id: conexión nueva con datos ya puestos. */
export function ConnDialog({ conn, note, done }) {
  const [c, setC] = useState({ ...BLANK, ...conn })
  const [page, setPage] = useState('main')
  const [pass, setPass] = useState('')
  const [secret, setSecret] = useState('') // contraseña SSH o frase de la clave
  const [byKey, setByKey] = useState(!!conn?.ssh?.key)
  const [state, setState] = useState(null) // { busy } | { ok } | { error } | { trust }
  const put = (p) => { setC({ ...c, ...p }); setState(null) }
  const up = (k) => (e) => put({ [k]: e.currentTarget.value })
  const ssh = (p) => put({ ssh: { ...c.ssh, ...p } })
  const lite = c.engine === 'sqlite'
  const lock = (isar) => ({ isar, read_only: isar || (!c.isar && c.read_only) })
  const engine = (v) => { const e = v === 'isar' ? 'sqlite' : v; put({ engine: e, ...lock(v === 'isar'), port: PORT[e], database: '', user: e === 'postgres' ? 'postgres' : 'root' }); if (e === 'sqlite' && page !== 'guard') setPage('main') }
  // Vacío al editar: se mantiene lo guardado
  const kept = conn?.save_password ? null : ''
  const password = pass || kept
  const sshSecret = secret || (conn?.ssh ? kept : '')
  const full = () => ({
    ...c, port: Number(c.port) || 0, name: c.name.trim() || (lite ? c.database.split(/[\\/]/).pop() : c.host),
    ssh: lite || !c.ssh ? null : { host: c.ssh.host.trim(), port: Number(c.ssh.port) || 22, user: c.ssh.user.trim(), key: byKey ? c.ssh.key.trim() : '' },
  })
  const missing = () => {
    if (lite) return !c.database && ['main', `Elige un archivo ${c.isar ? 'Isar' : 'SQLite'}.`]
    if (!c.host.trim()) return ['main', 'Escribe el servidor.']
    if (!c.ssh) return false
    if (!c.ssh.host.trim() || !c.ssh.user.trim()) return ['ssh', 'Escribe el servidor y el usuario del túnel SSH.']
    return byKey && !c.ssh.key.trim() && ['ssh', 'Elige el archivo de clave del túnel SSH.']
  }
  const check = () => { const m = missing(); if (m) { setPage(m[0]); setState({ error: m[1] }) } return !m }
  const test = async () => {
    if (!check()) return
    setState({ busy: true })
    try { setState({ ok: `Conexión correcta${c.ssh && !lite ? ' a través del túnel SSH' : ''}. Versión ${await call('test_connection', { config: full(), password, sshSecret })}` }) } catch (e) {
      const [mark, host, type, print] = String(e).split('|')
      setState(mark === 'HUELLA' ? { trust: { host, type, print } } : { error: String(e) })
    }
  }
  const trust = async (cmd, args) => { try { await call(cmd, args); test() } catch (e) { setState({ error: String(e) }) } }
  const save = async (connect) => {
    if (!check()) return
    setState({ busy: true })
    try {
      const s = await call('save_connection', { config: full(), password, sshSecret })
      done({ id: s.id, connect, password: s.save_password ? null : pass || null, sshSecret: s.save_password ? null : secret || null })
    } catch (e) { setState({ error: String(e) }) }
  }
  const pick = async () => {
    const p = await pickOpen(...(c.isar ? ['Isar', 'isar', '*'] : ['SQLite o Isar', 'db', 'sqlite', 'sqlite3', 'db3', 'isar', '*']))
    if (p) put({ database: p, ...lock(c.isar || /\.isar$/i.test(p)) })
  }
  const create = async () => {
    const p = await saveDialog({ defaultPath: 'nueva.db', filters: [{ name: 'SQLite', extensions: ['db', 'sqlite'] }] })
    if (!p) return
    try { await call('create_sqlite', { path: p }); put({ database: p }) } catch (e) { setState({ error: String(e) }) }
  }
  const busy = state?.busy
  const changed = state?.error?.includes('ha cambiado y no se ha conectado')
  const PEM = { name: 'Certificados', ext: ['pem', 'crt', 'cer', 'key', '*'] }
  return (
    <Modal help={{ guard: 'guard', ssh: 'ssh' }[page] ?? (c.isar ? 'isar' : 'conn')} title={conn?.id ? 'Editar conexión' : 'Nueva conexión'} onClose={() => done()} busy={busy} onSubmit={() => save(true)} foot={
      <><Btn onClick={test} busy={busy}>Probar</Btn><span class="grow" /><Btn onClick={() => save(false)} disabled={busy}>Guardar</Btn><Btn kind="pri" type="submit" disabled={busy}>Guardar y conectar</Btn></>
    }>
      {note && <p class="note">{note}</p>}
      <Segmented label="Apartado" value={page} onChange={setPage} items={[['main', 'General'], ...(lite ? [] : [['tls', 'Cifrado'], ['ssh', 'Túnel SSH']]), ['guard', 'Protección']]} />
      <div class="connpage">
        {page === 'main' && <>
          <div class="cols"><Field label="Motor"><Select label="Motor" value={kindOf(c)} onChange={engine} items={[['mysql', 'MySQL / MariaDB'], ['postgres', 'PostgreSQL'], ['sqlite', 'SQLite'], ['isar', 'Isar']]} /></Field>
            <Field label="Nombre"><input data-focus value={c.name} onInput={up('name')} placeholder={lite ? 'Se usará el del archivo' : 'Por ejemplo, Tienda local'} /></Field></div>
          {lite ? (
            <Field label="Archivo" hint={c.isar ? 'Solo para consultar. Se lee una copia y el archivo no se toca.' : undefined}>
              <div class="join"><input value={c.database} onInput={up('database')} placeholder={c.isar ? 'C:\\datos\\tienda.isar' : 'C:\\datos\\tienda.db'} spellcheck={false} /><Btn icon={FolderOpen} onClick={pick}>Elegir</Btn>{!c.isar && <Btn icon={Plus} onClick={create}>Crear</Btn>}</div>
            </Field>
          ) : <>
            <div class="cols c31"><Field label="Servidor" hint={c.ssh ? 'Tal como se ve desde el servidor SSH.' : undefined}><input value={c.host} onInput={up('host')} required spellcheck={false} /></Field><Field label="Puerto"><input value={c.port} onInput={up('port')} inputMode="numeric" pattern="[0-9]{1,5}" required /></Field></div>
            <div class="cols"><Field label="Usuario"><input value={c.user} onInput={up('user')} spellcheck={false} /></Field>
              <Field label="Contraseña"><input type="password" value={pass} onInput={(e) => { setPass(e.currentTarget.value); setState(null) }} placeholder={conn?.save_password ? 'Sin cambios' : ''} autocomplete="off" /></Field></div>
            <Field label="Base de datos inicial"><input value={c.database} onInput={up('database')} placeholder="Opcional" spellcheck={false} /></Field>
            <Check checked={c.save_password} onChange={(v) => put({ save_password: v })}>Guardar las contraseñas en el Administrador de credenciales de Windows</Check>
          </>}
        </>}
        {page === 'tls' && <>
          <Field label="Cifrado TLS" hint={TLS.find(([v]) => v === c.ssl)[2]}><Select label="Cifrado TLS" value={c.ssl} onChange={(ssl) => put({ ssl })} items={TLS.map(([v, t]) => [v, t])} /></Field>
          {c.ssl === 'verify' && <>
            <FileField label="Autoridad" hint="Certificado de la autoridad propia (PEM). Vacío: las que ya reconoce Windows." value={c.ssl_ca} onChange={(v) => put({ ssl_ca: v })} {...PEM} />
            <Field label="Nombre en el certificado" hint="Solo si no coincide con el servidor de la conexión."><input value={c.ssl_name} onInput={up('ssl_name')} placeholder={c.host} spellcheck={false} /></Field>
          </>}
          {c.ssl !== 'off' && <>
            <FileField label="Certificado de cliente" hint="Opcional, si el servidor lo pide." value={c.ssl_cert} onChange={(v) => put({ ssl_cert: v })} {...PEM} />
            <FileField label="Clave del certificado" value={c.ssl_key} onChange={(v) => put({ ssl_key: v })} {...PEM} />
          </>}
        </>}
        {page === 'ssh' && <>
          <Row title="Conectar por un túnel SSH" note="Para bases de datos que solo son accesibles desde otro servidor."><Switch label="Conectar por un túnel SSH" checked={!!c.ssh} onChange={(v) => put({ ssh: v ? { host: '', port: 22, user: '', key: '', ...conn?.ssh } : null })} /></Row>
          {c.ssh && <>
            <div class="cols c31"><Field label="Servidor SSH"><input value={c.ssh.host} onInput={(e) => ssh({ host: e.currentTarget.value })} spellcheck={false} /></Field><Field label="Puerto"><input value={c.ssh.port} onInput={(e) => ssh({ port: e.currentTarget.value })} inputMode="numeric" pattern="[0-9]{1,5}" /></Field></div>
            <Field label="Usuario"><input value={c.ssh.user} onInput={(e) => ssh({ user: e.currentTarget.value })} spellcheck={false} /></Field>
            <Segmented label="Forma de entrar" value={byKey} onChange={(v) => { setByKey(v); setState(null) }} items={[[false, 'Contraseña'], [true, 'Archivo de clave']]} />
            {byKey && <FileField label="Clave privada" value={c.ssh.key} onChange={(key) => ssh({ key })} name="Clave privada" ext={['*']} />}
            <Field label={byKey ? 'Frase de la clave' : 'Contraseña SSH'} hint={byKey ? 'Solo si la clave está protegida.' : undefined}><input type="password" value={secret} onInput={(e) => { setSecret(e.currentTarget.value); setState(null) }} placeholder={conn?.save_password && conn.ssh ? 'Sin cambios' : ''} autocomplete="off" /></Field>
          </>}
        </>}
        {page === 'guard' && <>
          <div class="field"><span>Marca</span><Segmented label="Marca" value={c.env ?? 'none'} onChange={(env) => put({ env })} items={[['none', 'Ninguna'], ...Object.entries(ENVS)]} /></div>
          <p class="dim">{c.env === 'prod' ? 'Se ve en rojo en toda la aplicación y se pide confirmación antes de DROP, TRUNCATE y de UPDATE o DELETE sin WHERE.' : 'Se ve junto al nombre, en las pestañas y sobre los datos.'}</p>
          {c.isar ? <p class="dim">Las bases de datos Isar siempre se abren en solo lectura.</p> : <Row title="Solo lectura" note="Permite consultar y exportar, pero no cambiar nada: ni datos ni estructura. Para una garantía total, usa además un usuario que solo tenga permiso de lectura."><Switch label="Solo lectura" checked={c.read_only} onChange={(read_only) => put({ read_only })} /></Row>}
        </>}
      </div>
      {state?.ok && <p class="note ok" role="status">{state.ok}</p>}
      {state?.trust && <div class="note trust" role="alert"><HostKey {...state.trust} /><Btn onClick={() => trust('ssh_trust', { host: state.trust.host, print: state.trust.print })}>Es correcta, continuar</Btn></div>}
      {state?.error && <p class="note err" role="alert">{state.error}</p>}
      {changed && <Btn onClick={() => trust('ssh_forget', { host: `${c.ssh.host.trim()}:${Number(c.ssh.port) || 22}` })}>Olvidar la huella guardada</Btn>}
    </Modal>
  )
}

/** Contraseñas que no se guardan. Devuelve { password, sshSecret }. */
export function Password({ conn, password, done }) {
  const [p, setP] = useState(password ?? '')
  const [s, setS] = useState('')
  return (
    <Modal title={`Contraseña de ${conn.name}`} onClose={() => done()} onSubmit={() => done({ password: p, sshSecret: s })} foot={<><Btn onClick={() => done()}>Cancelar</Btn><Btn kind="pri" type="submit">Conectar</Btn></>}>
      {conn.ssh && <Field label={conn.ssh.key ? 'Frase de la clave SSH, si tiene' : `Contraseña SSH de ${conn.ssh.user}`}><input type="password" value={s} onInput={(e) => setS(e.currentTarget.value)} autocomplete="off" /></Field>}
      <Field label={`Usuario ${conn.user}${conn.ssh ? ' de la base de datos' : ''}`}><input type="password" value={p} onInput={(e) => setP(e.currentTarget.value)} autocomplete="off" /></Field>
    </Modal>
  )
}

export const Trust = ({ done, ...key }) => (
  <Modal title="Servidor SSH desconocido" onClose={() => done()} onSubmit={() => done(true)} foot={<><Btn data-focus onClick={() => done()}>Cancelar</Btn><Btn kind="pri" type="submit">Es correcta, continuar</Btn></>}><HostKey {...key} /></Modal>
)

/** Sentencias que en producción no se ejecutan sin confirmar. */
export const Risk = ({ name, risks, done }) => (
  <Modal title={`Confirmar en producción: ${name}`} onClose={() => done()} onSubmit={() => done(true)} foot={<><Btn data-focus onClick={() => done()}>Cancelar</Btn><Btn kind="dan" type="submit">Ejecutar de todos modos</Btn></>}>
    <p>{risks.length === 1 ? 'Esta sentencia no se puede deshacer' : `Estas ${risks.length} sentencias no se pueden deshacer`} una vez confirmada{risks.length === 1 ? '' : 's'} en el servidor:</p>
    <div class="risks">{risks.map(([sql, why], i) => <div key={i}><p class="note err">{why}</p><pre class="code">{sql}</pre></div>)}</div>
  </Modal>
)
