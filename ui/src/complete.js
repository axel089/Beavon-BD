import { S, call } from './store.js'

const seen = new Map()
/**
 * Tablas, columnas y relaciones de una base (`{ schema, name, view, cols: [[nombre, tipo]], fks }`).
 * Se piden la primera vez que hacen falta y valen hasta que se vuelve a leer la lista de tablas, que es lo que pasa al cambiar la estructura.
 */
export function catalog(id, db) {
  const o = S.open[id]
  if (!o || !db) return Promise.resolve([])
  const key = `${id}|${db}`, tag = o.objects[db] ?? o.dbs
  const hit = seen.get(key)
  if (hit?.tag === tag) return hit.list
  const list = call('completions', { id, db }).then((c) => c.tables.map((t) => ({ ...t, db })), () => { seen.delete(key); return [] })
  seen.set(key, { tag, list })
  return list
}
