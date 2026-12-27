import './versions.css'
import { useEffect, useRef, useState } from 'preact/hooks'
import { ArrowLeftRight, ChevronRight, CircleDot, Copy, Ellipsis, Equal, GitCompareArrows, History, Pencil, Plus, RefreshCw, RotateCcw, Trash2 } from 'lucide-preact'
import { listen } from '@tauri-apps/api/event'
import { S, ask, call, conn, label, loadObjects, locked, openMenu, persist, toast } from './store.js'
import { Detail, KIND, NAME, ROUTINES, stamp } from './compare.jsx'
import { Btn, Check, Field, Help, IconBtn, Modal, Resizer, Row, Segmented, Select, Switch } from './ui.jsx'
import { plural } from './values.js'

// Una versión automática que no se pudo guardar se avisa aunque no haya ninguna pestaña de versiones abierta
listen('version-failed', (e) => toast(e.payload, 'error'))

const NOW = 'now'
const rtf = new Intl.RelativeTimeFormat('es', { numeric: 'auto' })
function ago(at) {
  const s = (at - Date.now()) / 1000
  for (const [u, n] of [['day', 86400], ['hour', 3600], ['minute', 60]]) if (Math.abs(s) >= n) return Math.abs(s) >= 30 * 86400 ? new Date(at).toLocaleDateString('es', { day: 'numeric', month: 'short', year: 'numeric' }) : rtf.format(Math.trunc(s / n), u)
  return 'ahora mismo'
}
const exact = (at) => new Date(at).toLocaleString('es', { day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit', second: '2-digit' })

/** Cambio de un objeto en una frase. */
function phrase(c) {
  if (c.status !== 'change') return `${c.status === 'add' ? 'Se creó' : 'Se eliminó'} ${c.name}`
  if (c.parts.length !== 1) return c.parts.length ? `${c.name}: ${c.parts.length} cambios` : `Cambió ${c.name}`
  const [kind, name, status] = c.parts[0]
  const what = name && name.length < 40 ? name : NAME[kind].toLowerCase()
  return status === 'add' ? `Se añadió ${what} a ${c.name}` : status === 'drop' ? `Se quitó ${what} de ${c.name}` : `Cambió ${what} en ${c.name}`
}
const brief = (i) => ({ name: i.name, status: i.status, parts: i.kind === 'table' && i.status === 'change' ? i.diffs.map((d) => [d.kind, d.name, d.b === null ? 'add' : d.a === null ? 'drop' : 'change']) : [] })
const summary = (l, none) => (l.length ? l.slice(0, 2).map(phrase).join('. ') + (l.length > 2 ? `. Y ${l.length - 2} más` : '') : none)

export function VersionsTab({ tab }) {
  const { conn: id, db, name } = tab
  const only = name ? [tab.schema ?? '', name] : null
  const what = name ? label(tab) : db === 'main' && conn(id)?.engine === 'sqlite' ? conn(id).name : db
  const [tl, setTl] = useState(null) // { list, damaged }
  const [error, setError] = useState(null)
  const [now, setNow] = useState(null) // cambios desde la última versión, o { error }
  const [pair, setPair] = useState(null) // [desde, hasta]
  const [res, setRes] = useState(null) // plan entre las dos, o { error }
  const [view, setView] = useState('diff')
  const [open, setOpen] = useState(new Set())
  const [all, setAll] = useState(false)
  const [width, setWidth] = useState(Number(localStorage.getItem('versWidth')) || 300)
  const [dialog, setDialog] = useState(null) // { save, edit } | { restore, only }
  const [done, setDone] = useState(null)
  const [, tick] = useState(0)
  const turn = useRef(0)
  const list = tl?.list ?? []

  const load = async (pick) => {
    setError(null); setNow(null)
    try {
      const t = await call('versions', { id, db, only })
      setTl(t)
      const has = (v) => v === NOW || t.list.some((x) => x.id === v)
      const last = t.list[0]?.id
      // El par nuevo es otro array: la comparación se repite aunque no cambie la selección
      setPair((p) => (!last ? null : pick ? [pick, NOW] : p && p.every(has) ? [...p] : [last, NOW]))
      if (last) setNow(await call('version_compare', { id, tab: tab.id, db, from: last, to: null, only }).then((r) => r.items.map(brief), (e) => ({ error: String(e) })))
    } catch (e) { setError(String(e)) }
  }
  useEffect(() => {
    load()
    const f = (e) => { if (e.detail.id === id && e.detail.db === db) load() }
    addEventListener('schema-changed', f)
    const t = setInterval(() => tick((n) => n + 1), 30000)
    return () => { removeEventListener('schema-changed', f); clearInterval(t) }
  }, [])
  useEffect(() => {
    const n = ++turn.current
    setRes(null)
    if (!pair) return
    const ref = (v) => (v === NOW ? null : v)
    call('version_compare', { id, tab: tab.id, db, from: ref(pair[0]), to: ref(pair[1]), only }).catch((e) => ({ error: String(e) })).then((r) => {
      if (n !== turn.current) return
      setRes(r)
      setOpen(new Set(r.items?.length <= 3 ? r.items.map(keyOf) : []))
    })
  }, [pair])

  const of = (v) => list.find((x) => x.id === v)
  const nameOf = (v) => (v === NOW ? 'Estado actual' : (of(v)?.name ?? ''))
  const target = pair && of(pair[0] === NOW ? pair[1] : pair[0])
  const choose = (i, v) => setPair((p) => (p[1 - i] === v ? [p[1], p[0]] : i ? [p[0], v] : [v, p[1]]))
  const remove = async (v) => {
    if (!(await ask('confirm', { title: `Eliminar «${v.name}»`, text: 'Ya no podrás comparar ni restaurar con esta versión. La base de datos no cambia.', action: 'Eliminar versión', danger: true }))) return
    try { await call('version_delete', { id, db, version: v.id }); load() } catch (e) { toast(e, 'error') }
  }
  const menu = (e, v, i) => openMenu(e, [
    { icon: GitCompareArrows, text: 'Comparar con el estado actual', run: () => setPair([v.id, NOW]) },
    list[i + 1] && { icon: History, text: 'Ver lo que cambió desde la anterior', run: () => setPair([list[i + 1].id, v.id]) },
    { icon: RotateCcw, text: name ? 'Restaurar la tabla' : 'Restaurar la base de datos', run: () => setDialog({ restore: v, only }) },
    '-',
    { icon: Pencil, text: 'Cambiar nombre y nota', run: () => setDialog({ save: true, edit: v }) },
    { icon: Trash2, text: 'Eliminar versión', danger: true, run: () => remove(v) },
  ])
  const saved = (keep) => { setDialog(null); setDone(null); load(keep) }
  const restored = (r) => {
    setDialog(null); setDone(r)
    if (S.open[id]?.objects[db]) loadObjects(id, db)
    dispatchEvent(new CustomEvent('schema-changed', { detail: { id, db } }))
  }

  const quiet = (v) => name && v.auto && v.changes?.length === 0 && !pair?.includes(v.id)
  const hidden = list.filter(quiet).length
  const dialogs = <>
    {dialog?.save && <SaveDialog {...{ id, db, tab, what, edit: dialog.edit }} onClose={() => setDialog(null)} onDone={saved} />}
    {dialog?.restore && <RestoreDialog {...{ id, db, tab, what, version: dialog.restore, only: dialog.only }} onClose={() => setDialog(null)} onDone={restored} onFail={() => dispatchEvent(new CustomEvent('schema-changed', { detail: { id, db } }))} />}
  </>
  const damaged = tl?.damaged.length > 0 && <p class="note err">{plural(tl.damaged.length, 'versión no se puede leer', 'versiones no se pueden leer')}. {tl.damaged[0]}</p>

  if (!tl) return <div class="tabbody">{error ? <div class="idle"><History size={28} strokeWidth={1.5} /><p role="alert">{error}</p><Btn icon={RefreshCw} onClick={() => load()}>Reintentar</Btn></div> : <div class="skel big"><i /><i /><i /><i /></div>}</div>
  if (!list.length) return (
    <div class="tabbody">
      <div class="idle"><History size={28} strokeWidth={1.5} /><p><b>Guarda cómo está {what} ahora</b></p>
        <p class="dim">Una versión recuerda la estructura: tablas, campos, índices, claves, vistas, triggers, procedimientos y funciones, sin los datos. Después puedes ver qué ha cambiado y volver atrás.</p>
        <p class="dim">Además, Beavon guarda una versión por su cuenta antes de cada cambio de estructura que hagas desde la aplicación.</p>
        <Btn icon={Plus} kind="pri" onClick={() => setDialog({ save: true })}>Guardar la primera versión</Btn></div>
      {damaged}{error && <p class="note err flat" role="alert">{error}</p>}{dialogs}
    </div>
  )
  return (
    <div class="tabbody vers">
      <aside class="vside" style={{ width: `${width}px` }}>
        <header><h2>Versiones</h2><Help id="versions" /><IconBtn icon={RefreshCw} label="Actualizar" onClick={() => load()} /><Btn icon={Plus} onClick={() => setDialog({ save: true })}>Guardar</Btn></header>
        <ol>
          <li class="live">
            <button type="button" class="ver" onClick={() => setPair([list[0].id, NOW])}><b>Estado actual</b>
              <span class={now?.error ? 'bad' : ''}>{!now ? 'Buscando cambios…' : now.error ?? summary(now, 'Sin cambios desde la última versión')}</span></button>
          </li>
          {list.map((v, i) => (all || !quiet(v)) && (
            <li key={v.id} class={target?.id === v.id ? 'on' : ''} onContextMenu={(e) => menu(e, v, i)}>
              <button type="button" class="ver" aria-current={target?.id === v.id || undefined} onClick={() => setPair([v.id, NOW])}>
                <b>{v.name}</b>
                <time dateTime={new Date(v.at).toISOString()} title={exact(v.at)}>{ago(v.at)} · {exact(v.at)}</time>
                <span>{!v.exists ? 'La tabla no existía' : v.changes ? summary(v.changes, 'Sin cambios') : name ? 'Primera versión' : `Primera versión, ${plural(v.tables, 'tabla', 'tablas')}`}</span>
                {v.note && <q>{v.note}</q>}
                <em class="tag">{v.auto ? 'Automática' : 'Manual'}</em>
              </button>
              <IconBtn icon={Ellipsis} label={`Opciones de ${v.name}`} aria-haspopup="menu" onClick={(e) => menu(e, v, i)} />
            </li>
          ))}
        </ol>
        {hidden > 0 && <Btn kind="ghost" onClick={() => setAll(!all)}>{all ? 'Ocultar las que no cambian la tabla' : `Mostrar ${plural(hidden, 'versión', 'versiones')} sin cambios en la tabla`}</Btn>}
        {damaged}
      </aside>
      <Resizer label="Ancho del panel de versiones" value={width} min={220} max={() => Math.max(220, innerWidth * .4)} onChange={(w) => { setWidth(w); persist('versWidth', w) }} onReset={() => { setWidth(300); persist('versWidth', 300) }} />
      <section class="vmain">
        {pair && <div class="vbar">
          {[['Desde', 0], ['Hasta', 1]].map(([t, i]) => <>
            {i === 1 && <IconBtn icon={ArrowLeftRight} label="Intercambiar las dos versiones" onClick={() => setPair([pair[1], pair[0]])} />}
            <div class="field"><span>{t}</span><Select label={t} value={pair[i]} onChange={(v) => choose(i, v)} items={[[NOW, 'Estado actual', { icon: CircleDot }], ...list.map((v) => [v.id, v.name, { icon: History, note: ago(v.at) }])]} /></div></>)}
        </div>}
        <div class="vtools">
          <Segmented label="Vista" value={view} onChange={setView} items={[['diff', 'Diferencias'], ['sql', 'SQL']]} />
          <span class="dim">{res?.items?.length > 0 && plural(res.items.length, 'objeto distinto', 'objetos distintos')}</span><span class="grow" />
          {target && !conn(id).isar && <Btn icon={RotateCcw} kind="pri" disabled={!!locked(id) || !res || pair.includes(NOW) && res.items?.length === 0} title={`Dejar ${what} como en «${target.name}»`} onClick={() => setDialog({ restore: target, only })}>Restaurar {name ? 'tabla' : 'BD'}</Btn>}
        </div>
        <div class="pane vbody">
          {error && <p class="note err" role="alert">{error}</p>}
          {done && <Done r={done} onClose={() => setDone(null)} />}
          {res?.notes?.map((n) => <p key={n} class="note">{n}</p>)}
          {!res ? <div class="skel big"><i /><i /><i /></div> : res.error ? <p class="note err" role="alert">{res.error}</p>
            : !res.items.length ? <div class="idle"><Equal size={28} strokeWidth={1.5} /><p>No hay diferencias.</p><p class="dim">{name ? `«${what}» tiene` : 'Las tablas, vistas, triggers y rutinas tienen'} la misma estructura en «{nameOf(pair[0])}» y «{nameOf(pair[1])}».</p></div>
              : view === 'sql' ? <Sql sql={res.sql} text={`Convierte «${nameOf(pair[0])}» en «${nameOf(pair[1])}».`} />
                : <ul class="objs">{res.items.map((o) => { const k = keyOf(o), I = KIND[o.kind], is = open.has(k); return (
                  <li key={k}><div>
                    <button type="button" class="obj" aria-expanded={is} onClick={() => { const n = new Set(open); is ? n.delete(k) : n.add(k); setOpen(n) }}><ChevronRight size={14} class={`chev ${is ? 'open' : ''}`} /><I size={15} strokeWidth={1.75} /><b>{o.schema && o.schema !== 'public' ? `${o.schema}.` : ''}{o.name}</b>
                      <span class={`tag ${o.status}`}>{{ add: 'Añadido', drop: 'Eliminado' }[o.status] ?? plural(o.diffs.length, 'diferencia', 'diferencias')}</span></button>
                    {!name && target && !conn(id).isar && o.kind === 'table' && <Btn kind="ghost" disabled={!!locked(id)} title={locked(id) ?? `Dejar solo «${o.name}» como en «${target.name}»`} onClick={() => setDialog({ restore: target, only: [o.schema, o.name] })}>Restaurar solo esta</Btn>}
                  </div>
                    {/* El motor da el lado final como «a»; aquí el tiempo va de izquierda a derecha */}
                    {is && <Detail o={{ ...o, diffs: o.diffs.map((d) => ({ ...d, a: d.b, b: d.a })) }} a={nameOf(pair[0])} b={nameOf(pair[1])} />}
                  </li>
                ) })}</ul>}
        </div>
      </section>
      {dialogs}
    </div>
  )
}

const keyOf = (o) => `${o.kind}|${o.schema}|${o.name}|${o.kind === 'trigger' ? o.diffs[0].name : ''}`
const copy = (t, m) => navigator.clipboard.writeText(t).then(() => toast(m))

const Sql = ({ sql, text }) => (
  <div class="vsql"><div><p class="dim">{text}</p>{sql.length > 0 && <Btn icon={Copy} onClick={() => copy(`${sql.join(';\n\n')};`, 'SQL copiado.')}>Copiar</Btn>}</div>
    {sql.length > 0 && <pre class="code" tabIndex={0}>{sql.join(';\n\n')};</pre>}</div>
)

const Done = ({ r, onClose }) => (
  <div class={`note ${r.left.length ? 'err' : 'ok'} vdone`} role="status">
    <p>{r.left.length ? `Se restauró en parte. Sigue siendo distinto: ${r.left.join(', ')}.` : `Restaurado y comprobado: ${r.what} ya es igual que «${r.version}».`} {r.statements > 0 && `${plural(r.statements, 'sentencia ejecutada', 'sentencias ejecutadas')}.`}</p>
    {r.warnings.map((w) => <p key={w}>{w}</p>)}
    {r.backup && <p class="path">Copia de seguridad: {r.backup}<IconBtn icon={Copy} size={14} label="Copiar la ruta" onClick={() => copy(r.backup, 'Ruta copiada.')} /></p>}
    <Btn kind="ghost" onClick={onClose}>Cerrar</Btn>
  </div>
)

function SaveDialog({ id, db, tab, what, edit, onClose, onDone }) {
  const [name, setName] = useState(edit?.name ?? '')
  const [note, setNote] = useState(edit?.note ?? '')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState(null)
  const go = async () => {
    if (!name.trim()) return
    setBusy(true)
    try {
      const gaps = await (edit ? call('version_edit', { id, db, version: edit.id, name, note }) : call('version_save', { id, tab: tab.id, db, name, note }))
      if (gaps?.length) toast(`Versión guardada, pero incompleta. ${gaps.join(' ')}`, 'error')
      onDone()
    } catch (e) { setError(String(e)); setBusy(false) }
  }
  return (
    <Modal help="versions" title={edit ? 'Cambiar nombre y nota' : 'Guardar versión'} onClose={onClose} busy={busy} onSubmit={go} foot={<><Btn onClick={onClose} disabled={busy}>Cancelar</Btn><Btn kind="pri" type="submit" busy={busy} disabled={!name.trim()}>Guardar</Btn></>}>
      {!edit && <p class="dim">{tab.name ? `Se guarda la estructura de toda la base de datos, también la de «${what}», sin los datos.` : `Se guarda la estructura de ${what}, sin los datos.`}</p>}
      <Field label="Nombre"><input value={name} maxLength={120} onInput={(e) => setName(e.currentTarget.value)} placeholder="Por ejemplo, Antes de añadir facturas" /></Field>
      <Field label="Nota (opcional)"><textarea class="vnote" value={note} maxLength={2000} onInput={(e) => setNote(e.currentTarget.value)} /></Field>
      {error && <p class="note err" role="alert">{error}</p>}
    </Modal>
  )
}

function RestoreDialog({ id, db, tab, what, version, only, onClose, onDone, onFail }) {
  const [plan, setPlan] = useState(null)
  const [error, setError] = useState(null)
  const [backup, setBackup] = useState(false)
  const [sure, setSure] = useState(false)
  const [busy, setBusy] = useState(false)
  const scope = only ? `«${only[1]}»` : what
  const args = { id, tab: tab.id, db, version: version.id, only }
  const read = async () => {
    setPlan(null); setSure(false)
    try {
      const p = await call('version_plan', args)
      setPlan(p); setBackup(p.lost_tables.length + p.lost_columns.length > 0)
    } catch (e) { setError((x) => x ?? String(e)) }
  }
  useEffect(() => { read() }, [])
  const lost = plan ? plan.lost_tables.length + plan.lost_columns.length : 0
  const gone = plan?.lost_routines.length ?? 0
  const drops = plan?.items.filter((i) => i.status === 'drop' && i.kind !== 'table' && !ROUTINES[i.kind]).map((i) => i.name) ?? []
  const notes = [...new Set([...(plan?.notes ?? []), ...(plan?.items.map((i) => i.note).filter(Boolean) ?? [])])]
  const ready = plan?.sql.length > 0 && (!(lost || gone) || sure)
  const go = async () => {
    if (!ready) return
    setBusy(true); setError(null)
    try {
      onDone({ ...(await call('version_restore', { ...args, sql: plan.sql, backup: backup ? `${what} ${stamp()}` : null })), what: scope, version: version.name })
    } catch (e) {
      // MySQL confirma cada cambio: lo que queda por hacer puede ser otro
      setError(String(e)); setBusy(false); onFail(); read()
    }
  }
  return (
    <Modal help="restore" wide title={`Restaurar ${scope}`} onClose={onClose} busy={busy} onSubmit={go} foot={<><Btn onClick={onClose} disabled={busy}>Cancelar</Btn><Btn kind={lost || gone || drops.length ? 'dan' : 'pri'} type="submit" icon={RotateCcw} busy={busy} disabled={!ready}>{lost ? 'Restaurar y borrar esos datos' : 'Restaurar'}</Btn></>}>
      <p>{scope} quedará como en «{version.name}», del {exact(version.at)}. Solo cambia la estructura; antes se guarda una versión automática de cómo está ahora.</p>
      {error && <p class="note err pre" role="alert">{error}</p>}
      {!plan && !error && <div class="skel"><i /><i /></div>}
      {plan && !plan.sql.length && !notes.length && <p class="note ok">Ya es igual que esa versión. No hay nada que restaurar.</p>}
      {lost > 0 && <div class="note err vlost"><b>Se pierden datos</b>
        {plan.lost_tables.length > 0 && <p>{plan.lost_tables.length === 1 ? 'Desaparece la tabla, con todas sus filas:' : 'Desaparecen las tablas, con todas sus filas:'} <code>{plan.lost_tables.join(', ')}</code></p>}
        {plan.lost_columns.length > 0 && <p>{plan.lost_columns.length === 1 ? 'Desaparece el contenido del campo:' : 'Desaparece el contenido de los campos:'} <code>{plan.lost_columns.join(', ')}</code></p>}
        <p>Si algo cambió de nombre, se borra el actual y se crea vacío con el nombre antiguo.</p></div>}
      {gone > 0 && <div class="note err vlost"><b>Se eliminan rutinas</b><p>No estaban en esa versión: <code>{plan.items.filter((i) => i.status === 'drop' && ROUTINES[i.kind]).map((i) => i.name).join(', ')}</code></p><p>Su código queda guardado en la versión automática que se crea antes de restaurar.</p></div>}
      {drops.length > 0 && <p class="note">También se eliminan vistas o triggers que no estaban en esa versión: {drops.join(', ')}.</p>}
      {notes.map((n) => <p key={n} class="note">{n}</p>)}
      {plan?.sql.length > 0 && <><Sql sql={plan.sql} text={`Se ejecutará en ${what}, ${plural(plan.sql.length, 'sentencia', 'sentencias')}:`} />
        <Row title="Copia de seguridad con datos" note="Guarda antes la base de datos completa en la carpeta de copias."><Switch label="Copia de seguridad con datos" checked={backup} onChange={setBackup} disabled={busy} /></Row>
        {lost + gone > 0 && <Check checked={sure} onChange={setSure} disabled={busy}>{!lost ? 'Entiendo que esas rutinas se eliminan de la base de datos' : backup ? 'Entiendo que esos datos se borran de la base de datos' : 'Entiendo que esos datos se borran y no quedará ninguna copia'}</Check>}</>}
    </Modal>
  )
}
