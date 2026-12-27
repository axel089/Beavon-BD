import { Lock } from 'lucide-preact'
import { conn } from './store.js'
import './env.css'

export const ENVS = { dev: 'Desarrollo', test: 'Pruebas', prod: 'Producción' }
const SHORT = { dev: 'DES', test: 'PRU', prod: 'PROD' }
const marked = (c) => c && (ENVS[c.env] || c.read_only)

/** Etiqueta breve junto al nombre de la conexión: siempre con texto, no solo color. */
export function EnvTag({ c }) {
  if (!marked(c)) return null
  const full = [ENVS[c.env], c.read_only && 'Solo lectura'].filter(Boolean).join(', ')
  return <span class={`envtag env ${c.env}`} role="img" aria-label={full} title={full}>{SHORT[c.env]}{c.read_only && <Lock size={11} strokeWidth={2.25} />}</span>
}

/** Franja sobre el contenido de la pestaña, una por cada conexión marcada que usa. */
export function EnvBar({ tab }) {
  const ids = [...new Set([tab?.conn, tab?.a?.id, tab?.b?.id])]
  return ids.map(conn).filter(marked).map((c) => (
    <div key={c.id} class={`envbar env ${c.env}`} role="note">
      {c.read_only && <Lock size={13} strokeWidth={2} />}<b>{ENVS[c.env] ?? 'Solo lectura'}</b>
      <span>{c.name}{c.isar ? '. Ves una copia del archivo Isar: no se pueden hacer cambios.' : c.read_only ? (ENVS[c.env] ? '. Solo lectura: no se pueden hacer cambios.' : '. No se pueden hacer cambios.') : c.env === 'prod' ? (tab.kind === 'simulate' ? '. Lo que pruebes aquí no cambia nada hasta que lo apliques.' : '. Los cambios afectan a datos reales.') : ''}</span>
    </div>
  ))
}

/** Aviso dentro de un diálogo que va a escribir en producción. */
export const ProdNote = ({ id }) => (conn(id)?.env === 'prod' ? <p class="note err">Vas a cambiar «{conn(id).name}», que es producción.</p> : null)
