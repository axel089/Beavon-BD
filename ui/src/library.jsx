import './library.css'
import { useState } from 'preact/hooks'
import { History, Search, SquareArrowOutUpRight, Star, Trash2, X } from 'lucide-preact'
import { S, ask, conn, connect, newSql, persist, redact, set, toast, uid } from './store.js'
import { Btn, Check, Field, Help, IconBtn, Modal, Segmented } from './ui.jsx'
import { num, plural } from './values.js'

/* Historial: { conn, db, sql, at, ms, rows, affected, error }. Favoritas: { id, name, sql, db, conn }; conn null vale para todas. */

const ONE = 100_000 // letras por consulta
/** Guarda el historial sin pasar de 500 consultas ni de un millón de letras. */
function keep(list) {
  let room = 1e6
  const history = list.slice(0, 500).filter((h) => (room -= h.sql.length) > 0)
  try { persist('history', history) } catch { return history.length > 1 ? keep(history.slice(0, history.length >> 1)) : undefined }
  set({ history })
}

/** Apunta lo ejecutado. Las contraseñas no se guardan, ni el error que podría repetirlas. */
export async function remember({ sql, error, ...h }) {
  try {
    const safe = await redact(h.conn, sql)
    const text = safe.length > ONE ? `${safe.slice(0, ONE)}\n-- (recortada)` : safe
    if (error && safe !== sql) error = 'Falló. El mensaje no se guarda porque puede incluir la contraseña.'
    keep([{ ...h, sql: text, error: error?.slice(0, 500), at: Date.now() }, ...S.history.filter((x) => x.sql !== text || x.conn !== h.conn)])
  } catch { /* sin ocultar no se guarda */ }
}

/** Una vez: quita las contraseñas de lo que guardaron las versiones anteriores. */
export async function cleanSaved() {
  if (localStorage.getItem('clean')) return
  try {
    const old = JSON.parse(localStorage.getItem('drafts') ?? '{}')
    for (const [id, list] of Object.entries(old)) for (const d of list) if (d.sql) d.sql = await redact(id, d.sql)
    persist('drafts', old)
    const history = []
    for (const h of S.history) history.push({ ...h, sql: await redact(h.conn, h.sql) })
    keep(history)
    persist('clean', 1)
  } catch { /* se reintenta al abrir */ }
}

const saveFavorites = (favorites) => {
  try { persist('favorites', favorites) } catch { return toast('No queda espacio para guardar más favoritas.', 'error') }
  set({ favorites })
  return true
}

/** Pide un nombre y guarda la consulta. */
export async function addFavorite({ sql, conn: id, db }) {
  if (!sql.trim()) return toast('Escribe primero una consulta.')
  if (sql.length > ONE) return toast('La consulta es demasiado larga para guardarla en favoritas. Guárdala como archivo.')
  let safe
  try { safe = await redact(id, sql.trim()) } catch (e) { return toast(e, 'error') }
  const f = await ask('favorite', { sql: safe, conn: id, hidden: safe !== sql.trim() })
  if (!f) return
  if (saveFavorites([{ id: uid(), name: f.name, sql: safe, db, conn: f.all ? null : id }, ...S.favorites.filter((x) => !twin(x, f.name, f.all ? null : id))])) toast(`«${f.name}» guardada en favoritas.`)
}
const twin = (x, name, id) => x.name.toLowerCase() === name.toLowerCase() && x.conn === id

export function FavoriteDialog({ sql, conn: id, hidden, done }) {
  const [name, setName] = useState('')
  const [all, setAll] = useState(false)
  const again = S.favorites.some((x) => twin(x, name.trim(), all ? null : id))
  return (
    <Modal help="library" title="Guardar en favoritas" onClose={() => done()} onSubmit={() => name.trim() && done({ name: name.trim(), all })}
      foot={<><Btn onClick={() => done()}>Cancelar</Btn><Btn kind="pri" type="submit" disabled={!name.trim()}>{again ? 'Reemplazar' : 'Guardar'}</Btn></>}>
      <Field label="Nombre" hint={again ? 'Ya hay una favorita con ese nombre: se reemplaza.' : undefined}><input data-focus value={name} maxLength={80} onInput={(e) => setName(e.currentTarget.value)} /></Field>
      <Check checked={all} onChange={setAll}>Disponible en todas las conexiones</Check>
      {hidden && <p class="note">La contraseña no se guarda. Tendrás que escribirla cada vez que uses esta consulta.</p>}
      <pre class="code">{sql}</pre>
    </Modal>
  )
}

/** Abre la consulta en una pestaña nueva, en la conexión donde se usó. */
export async function openSaved(x, here) {
  const id = conn(x.conn) ? x.conn : (here?.conn ?? Object.keys(S.open)[0])
  if (!id) return toast('Abre primero una conexión.')
  if (!(await connect(id, null, true))) return
  const known = conn(id).engine === 'sqlite' || S.open[id].dbs.includes(x.db)
  newSql(id, known ? x.db : here?.conn === id ? here.db : undefined, x.sql, x.name)
}

function when(at) {
  const d = new Date(at), time = d.toLocaleTimeString('es', { hour: '2-digit', minute: '2-digit' })
  const days = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(at).setHours(0, 0, 0, 0)) / 864e5)
  return `${days === 0 ? 'Hoy' : days === 1 ? 'Ayer' : d.toLocaleDateString('es', { day: 'numeric', month: 'short', year: days > 300 ? 'numeric' : undefined })}, ${time}`
}
const plain = (s) => s.toLowerCase().normalize('NFD').replace(/\p{M}/gu, '')
const SHOWN = 200

/** Panel de la pestaña de consulta. `use` pone el SQL en el editor. */
export function Library({ tab, use, onClose }) {
  const [kind, setKind] = useState('history')
  const [q, setQ] = useState('')
  const [mine, setMine] = useState(true)
  const past = kind === 'history'
  const s = plain(q.trim())
  const list = (past ? S.history : S.favorites).filter((x) => (!mine || x.conn === tab.conn || (!past && !x.conn)) && (!s || plain(`${x.name ?? ''} ${x.sql} ${x.db ?? ''} ${conn(x.conn)?.name ?? ''}`).includes(s)))
  const drop = async (x) => {
    if (past) return keep(S.history.filter((h) => h !== x))
    if (await ask('confirm', { title: `Borrar «${x.name}»`, text: 'La consulta sale de tus favoritas. No cambia nada en la base de datos.', action: 'Borrar', danger: true })) saveFavorites(S.favorites.filter((f) => f.id !== x.id))
  }
  return (
    <aside class="lib" aria-label="Historial y favoritas" onKeyDown={(e) => { if (e.key === 'Escape') { e.stopPropagation(); onClose() } }}>
      <header><Segmented label="Lista" value={kind} onChange={setKind} items={[['history', 'Historial'], ['favorites', 'Favoritas']]} /><span class="grow" /><Help id="library" /><IconBtn icon={X} label="Cerrar" onClick={onClose} /></header>
      <div class="lib-find">
        <div class="search"><Search size={15} strokeWidth={1.75} /><input type="search" autofocus placeholder="Buscar" aria-label={past ? 'Buscar en el historial' : 'Buscar en las favoritas'} value={q} onInput={(e) => setQ(e.currentTarget.value)} /></div>
        <Check checked={mine} onChange={setMine}>Solo esta conexión</Check>
      </div>
      {!list.length ? (
        <div class="idle">{past ? <History size={26} strokeWidth={1.5} /> : <Star size={26} strokeWidth={1.5} />}<p>{q ? `Nada coincide con «${q}».` : past ? 'Aquí verás lo que ejecutes.' : 'Todavía no hay favoritas.'}</p>{!q && !past && <p class="dim">Guarda una con la estrella del editor o del historial.</p>}</div>
      ) : (
        <ul>{list.slice(0, SHOWN).map((x) => (
          <li key={x.id ?? `${x.at}${x.conn}`}>
            <button type="button" class="lib-use" title="Poner en el editor" onClick={() => use(x.sql)}>
              {x.name && <b>{x.name}</b>}
              <code>{x.sql.slice(0, 300)}</code>
              {x.error && <span class="lib-bad">{x.error.split('\n')[0]}</span>}
              <small>{[past && when(x.at), !past && !x.conn && 'Todas las conexiones', (!mine || !past) && conn(x.conn)?.name, x.db !== 'main' && x.db, x.ms != null && `${num(x.ms)} ms`, x.error ? 'Error' : x.rows != null ? plural(x.rows, 'fila', 'filas') : x.affected != null && plural(x.affected, 'afectada', 'afectadas')].filter(Boolean).join(' · ')}</small>
            </button>
            <span class="lib-ops">
              <IconBtn icon={SquareArrowOutUpRight} size={15} label="Abrir en una pestaña nueva" onClick={() => openSaved(x, tab)} />
              {past && <IconBtn icon={Star} size={15} label="Guardar en favoritas" onClick={() => addFavorite({ ...x, conn: conn(x.conn) ? x.conn : tab.conn })} />}
              <IconBtn icon={Trash2} size={15} label={past ? 'Borrar del historial' : 'Borrar de favoritas'} onClick={() => drop(x)} />
            </span>
          </li>
        ))}{list.length > SHOWN && <li class="hint">Hay {num(list.length - SHOWN)} más. Búscalas por su texto.</li>}</ul>
      )}
    </aside>
  )
}
