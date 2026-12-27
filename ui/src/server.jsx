import { useEffect, useRef, useState } from 'preact/hooks'
import { listen } from '@tauri-apps/api/event'
import { Activity, CirclePause, Copy, Ellipsis, Maximize2, RefreshCw, Unplug, Wrench } from 'lucide-preact'
import { S, ask, call, conn, locked, long, openMenu, set, toast } from './store.js'
import { writes } from './sidebar.jsx'
import { Btn, Help, IconBtn, Modal, Switch } from './ui.jsx'
import { Skeleton } from './table.jsx'
import { num, plural } from './values.js'

const time = (s) => (s == null ? '' : s < 60 ? `${num(s)} s` : s < 3600 ? `${num(Math.floor(s / 60))} min` : s < 86400 ? `${num(Math.floor(s / 3600))} h` : plural(Math.floor(s / 86400), 'día', 'días'))
const WHAT = { run: 'Ejecutando', idle: 'Inactivo', tx: 'Transacción abierta' }

/** Qué se está ejecutando en el servidor. Se actualiza solo mientras se mira. */
export function ProcsTab({ tab, on }) {
  const { conn: id } = tab
  const [list, setList] = useState(null)
  const [error, setError] = useState(null)
  const [idle, setIdle] = useState(false)
  const [live, setLive] = useState(true)
  const busy = useRef(false)
  const load = async () => {
    if (busy.current) return
    busy.current = true
    try { setList(await call('procs', { id })); setError(null) } catch (e) { setError(String(e)) } finally { busy.current = false }
  }
  useEffect(() => {
    if (!on) return
    load()
    if (!live) return
    const t = setInterval(() => { if (!document.hidden && !S.menu && !S.dialog) load() }, 3000)
    return () => clearInterval(t)
  }, [on, live])
  const who = (pid) => { const p = list.find((x) => x.id === pid); return p ? `${p.user} (${pid})` : `proceso ${pid}` }
  const kill = async (p, close) => {
    const holds = list.filter((x) => x.waits.includes(p.id)).length
    if (!(await ask('confirm', {
      id, danger: true, title: close ? `Cerrar la conexión de ${p.user}` : `Detener la consulta de ${p.user}`,
      text: `${close ? 'Se corta su conexión y se deshace lo que no haya confirmado con COMMIT.' : 'La consulta se interrumpe; su conexión sigue abierta.'}${holds ? ` Con ello ${holds === 1 ? 'puede seguir el proceso que espera' : `pueden seguir los ${holds} procesos que esperan`}.` : ''}${p.own ? ' Es una conexión de Beavon.' : ''}`,
      action: close ? 'Cerrar conexión' : 'Detener consulta',
    }))) return
    try { await call('proc_kill', { id, pid: p.id, close: !!close }); toast(close ? 'Conexión cerrada.' : 'Consulta detenida.') } catch (e) { toast(e, 'error') }
    setTimeout(load, 300)
  }
  const menu = (p) => [
    { icon: Maximize2, text: 'Ver consulta completa', disabled: !p.sql, run: () => ask('text', { title: `Consulta de ${p.user}`, text: p.sql }) },
    { icon: Copy, text: 'Copiar consulta', disabled: !p.sql, run: () => navigator.clipboard.writeText(p.sql) },
    '-',
    p.what === 'run' && writes(id, { icon: CirclePause, text: 'Detener consulta…', danger: true, run: () => kill(p) }),
    writes(id, { icon: Unplug, text: 'Cerrar conexión…', danger: true, run: () => kill(p, true) }),
  ]
  const blocks = (p) => (list ?? []).filter((x) => x.waits.includes(p.id))
  const rank = (p) => (blocks(p).length ? 0 : p.waits.length ? 1 : p.what === 'run' ? 2 : p.what === 'tx' ? 3 : 4)
  const shown = (list ?? []).filter((p) => idle || p.what !== 'idle' || blocks(p).length).sort((a, b) => rank(a) - rank(b))
  const stuck = (list ?? []).filter((p) => p.waits.length).length
  const n = (k) => list.filter((p) => p.what === k).length
  return (
    <div class="tabbody"><div class="pane dbview">
      <header>
        <div><h1>Procesos de {conn(id).name}<Help id="procs" /></h1><p class="dim">{list ? `${plural(n('run'), 'consulta en marcha', 'consultas en marcha')}, ${plural(n('idle') + n('tx'), 'conexión en espera', 'conexiones en espera')}` : 'Leyendo…'}</p></div>
        <span class="grow" />
        <label class="inner-sw"><Switch label="Mostrar las inactivas" checked={idle} onChange={setIdle} />Mostrar las inactivas</label>
        <label class="inner-sw"><Switch label="Actualizar solo" checked={live} onChange={setLive} />Actualizar solo</label>
        <IconBtn icon={RefreshCw} label="Actualizar" onClick={load} />
      </header>
      {error && <p class="note err" role="alert">{error}</p>}
      {stuck > 0 && <p class="note err" role="status">{stuck === 1 ? 'Hay un proceso esperando' : `Hay ${stuck} procesos esperando`} a que otro termine. {stuck === 1 ? 'El que lo bloquea' : 'Los que bloquean'} aparece{stuck === 1 ? '' : 'n'} primero.</p>}
      {!list && !error ? <Skeleton /> : list && !shown.length ? <div class="idle"><Activity size={28} strokeWidth={1.5} /><p>Ahora mismo no se está ejecutando nada.</p><p class="dim">Las consultas aparecerán aquí en cuanto empiecen.</p></div> : list && (
        <table class="plain procs">
          <thead><tr><th>Estado</th><th>Usuario</th><th>BD</th><th>Consulta</th><th class="num">Tiempo</th><th /></tr></thead>
          <tbody>{shown.map((p) => { const b = blocks(p); return (
            <tr key={p.id} onContextMenu={(e) => openMenu(e, menu(p).filter(Boolean))}>
              <td>{b.length ? <span class="tag bad">Bloquea a {b.length}</span> : p.waits.length ? <span class="tag warn">Esperando</span> : <span class={`tag ${p.what === 'run' ? 'good' : ''}`}>{WHAT[p.what]}</span>}</td>
              <td><b>{p.user}</b><small>{p.own ? 'Beavon' : p.host.replace(/\/(32|128)$/, '')}</small></td><td>{p.db}</td>
              <td class="q1"><code title={p.sql}>{p.sql || p.state || '—'}</code>{p.waits.length > 0 && <small>Espera a {p.waits.map(who).join(', ')}</small>}</td>
              <td class="num">{time(p.secs)}</td>
              <td class="ops">{b.length > 0 && !locked(id) && <Btn kind="dan" onClick={() => kill(p, true)}>Cerrar</Btn>}<IconBtn icon={Ellipsis} label={`Opciones del proceso ${p.id}`} onClick={(e) => openMenu(e, menu(p).filter(Boolean))} /></td>
            </tr>
          ) })}</tbody>
        </table>
      )}
    </div></div>
  )
}

const CARE = {
  check: ['Revisar', 'Busca daños en los datos y los índices.', 'Sin problemas'],
  optimize: ['Optimizar', 'Vuelve a escribir la tabla para recuperar espacio.', 'Espacio recuperado'],
  analyze: ['Actualizar estadísticas', 'Ayuda al servidor a elegir el índice más rápido.', 'Estadísticas al día'],
  repair: ['Reparar', 'Intenta arreglar una tabla dañada.', 'Reparación terminada'],
}
/** Submenú de mantenimiento; sin `o`, para toda la base. */
export function careMenu(id, db, o) {
  const e = conn(id).engine
  if (conn(id).isar) return null
  const ops = Object.keys(CARE).filter((k) => !(e === 'postgres' && k === 'check') && !(e === 'sqlite' && o && k === 'optimize'))
  return { icon: Wrench, text: 'Mantenimiento', items: ops.map((k) => {
    const text = k === 'repair' && e !== 'mysql' ? 'Rehacer índices' : k === 'optimize' && e === 'sqlite' ? 'Compactar archivo' : CARE[k][0]
    return writes(id, { text: `${text}${k === 'optimize' || k === 'repair' ? '…' : ''}`, run: () => care(id, db, o, k, text) })
  }) }
}
async function care(id, db, o, op, text) {
  const what = o ? o.name : 'todas las tablas'
  if ((op === 'optimize' || op === 'repair') && !(await ask('confirm', { id, title: `${text}: ${what}`, text: `${o ? 'La tabla puede' : 'Las tablas pueden'} quedar en espera mientras dura, y con muchos datos puede tardar varios minutos. Los datos no cambian.`, action: text }))) return
  let off
  try {
    const r = await long(`${text}: ${what}.`, id, async (job) => {
      off = await listen('care', ({ payload: p }) => { const t = p.job === job && S.toasts.find((x) => x.id === job); if (t && p.total > 1) t.text = `${text}: ${p.name} (${p.done + 1} de ${p.total}).`, set({}) })
      return call('maintain', { id, job, db, tables: o ? [{ db, schema: o.schema, name: o.name }] : [], op })
    })
    if (!r) return
    const odd = r.filter((x) => !x.ok || x.text)
    if (odd.length) return ask('care', { title: `${text}: ${what}`, list: r, good: CARE[op][2] })
    if (op === 'optimize' && conn(id).engine === 'sqlite') return toast('Archivo compactado.')
    toast(r.length ? `${CARE[op][2]}: ${o || r.length === 1 ? what : plural(r.length, 'tabla', 'tablas')}.` : 'La base de datos no tiene tablas.')
  } catch (e) { toast(e, 'error') } finally { off?.() }
}
export const CareDialog = ({ title, list, good, done }) => {
  const bad = list.filter((x) => !x.ok).length
  return (
    <Modal help="care" wide title={title} onClose={() => done()} onSubmit={() => done()} foot={<Btn kind="pri" type="submit">Cerrar</Btn>}>
      <p>{bad ? `${plural(bad, 'tabla necesita', 'tablas necesitan')} atención.` : 'Terminado, con avisos.'}</p>
      <div class="scroll"><table class="plain"><tbody>{[...list].sort((a, b) => a.ok - b.ok).map((x) => <tr key={x.name}><td><b>{x.name}</b></td><td class={x.ok ? 'dim' : 'badtext'}>{x.text || good}</td></tr>)}</tbody></table></div>
    </Modal>
  )
}
