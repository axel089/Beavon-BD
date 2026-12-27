/** Qué se iguala al comparar: filas (por clase de cambio, con excepciones por fila) y cambios de estructura que van juntos. */
export const KINDS = ['add', 'change', 'drop']
export const every = (v) => ({ add: v, change: v, drop: v, on: {}, off: {} })

export const rowOn = (p, s) => (p.on[s.id] ? true : p.off[s.id] ? false : p[s.status])
export function setRow(p, s, v) {
  const on = { ...p.on }, off = { ...p.off }
  delete on[s.id]; delete off[s.id]
  if (v !== p[s.status]) (v ? on : off)[s.id] = s.status
  return { ...p, on, off }
}
export function setKind(p, kind, v) {
  const rest = (l) => Object.fromEntries(Object.entries(l).filter((x) => x[1] !== kind))
  return { ...p, [kind]: v, on: rest(p.on), off: rest(p.off) }
}
/** La misma elección con el origen y el destino cambiados: lo que faltaba ahora sobra. */
export function flipped(p) {
  const turn = (l) => Object.fromEntries(Object.entries(l).map(([k, s]) => [k, s === 'add' ? 'drop' : s === 'drop' ? 'add' : s]))
  return { add: p.drop, change: p.change, drop: p.add, on: turn(p.on), off: turn(p.off) }
}
/** Filas marcadas de cada clase. */
export function picked(p, d) {
  const n = (l, k) => Object.values(l).filter((x) => x === k).length
  return Object.fromEntries(KINDS.map((k) => [k, p[k] ? Math.max(0, d[k] - n(p.off, k)) : Math.min(d[k], n(p.on, k))]))
}
/** Lo que espera el servidor; null es «todas». */
export const wire = (p) => (KINDS.every((k) => p[k]) && !Object.keys(p.off).length ? null : { add: p.add, change: p.change, drop: p.drop, on: Object.keys(p.on), off: Object.keys(p.off) })

const uses = (text, name) => !!text && new RegExp(`(?<![\\p{L}\\p{N}_$])${name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(?![\\p{L}\\p{N}_$])`, 'iu').test(text.split(/\bREFERENCES\b/i)[0])
/** Campos de una clave foránea o de un índice de MySQL, tal como los escribe el servidor. */
const fields = (text) => text?.match(/\(([^()]*)\)/)?.[1] ?? ''
const AUTO = /\bAUTO_INCREMENT\b/i
/** Por cada diferencia de una tabla, los índices de las que necesita: un índice no puede crearse sin su campo nuevo. */
export function needs(diffs) {
  const out = diffs.map(() => new Set())
  diffs.forEach((c, j) => {
    if (c.kind !== 'column') return
    diffs.forEach((x, i) => {
      if (i === j || x.kind === 'options' || (x.kind === 'column' && !/\bAS\s*\(|\bCHECK\b/i.test(`${x.a} ${x.b}`))) return
      if (c.b === null && uses(x.a, c.name)) out[i].add(j)
      if (c.a === null && uses(x.b, c.name)) out[j].add(i)
      // MySQL exige una clave para un campo autoincremental
      if (AUTO.test(c.a) && !AUTO.test(c.b) && ['primary', 'index'].includes(x.kind) && uses(x.a, c.name) && !uses(x.b, c.name)) out[j].add(i)
    })
  })
  // MySQL crea solo el índice de una clave foránea, y no deja quitarlo mientras ella siga
  diffs.forEach((f, i) => f.kind === 'fk' && diffs.forEach((x, j) => {
    if (x.kind !== 'index') return
    if (f.b === null && x.b === null && /^(UNIQUE )?KEY `/.test(x.a) && fields(x.a).startsWith(fields(f.a))) out[i].add(j)
    if (f.a === null && x.a === null && /^(UNIQUE )?KEY `/.test(x.b) && fields(x.b).startsWith(fields(f.b))) out[j].add(i)
  }))
  return out
}
const bare = (t) => t.replace(/[`"\[\]\s]/g, '').toLowerCase()
/** Nombre de una tabla o de una parte que vale en los dos sentidos y entre motores: ni el esquema «public», ni las mayúsculas, ni el nombre que cada motor da a sus claves. */
export const nameOf = (o) => `${o.kind}|${o.schema && o.schema !== 'public' ? `${o.schema}.`.toLowerCase() : ''}${o.name.toLowerCase()}`
const partOf = (d) => (d.kind === 'primary' ? 'primary' : ['fk', 'index'].includes(d.kind) && fields(d.a ?? d.b) ? `${d.kind}|${bare(fields(d.a ?? d.b))}` : `${d.kind}|${d.name.toLowerCase()}`)
/**
 * Lo marcado, para volver a marcarlo con el origen y el destino cambiados.
 * `objs`: { kind, schema, name, status, diffs, on: [marcada cada parte], all, rows }. `was`: lo que devolvió la vez anterior.
 */
export function carried(objs, was) {
  return new Map(objs.map((o) => {
    const parts = new Map()
    o.diffs.forEach((d, i) => { const k = partOf(d); parts.set(k, o.on[i] && parts.get(k) !== false) }) // dos iguales con marcas distintas: sin marcar
    const old = o.status === 'drop' && !o.all && was?.get(nameOf(o))?.half
    // Una tabla nueva elegida a medias, al revés sería una tabla que se borra: queda sin marcar, y se recuerda por si se vuelve
    return [nameOf(o), old ? { ...old, half: null } : { all: o.all, parts, rows: o.rows && flipped(o.rows), half: o.status === 'add' && !o.all ? { all: false, parts, rows: o.rows } : null }]
  }))
}
/** Qué partes de `o`, ya con el sentido cambiado, quedan marcadas. Lo que no se reconoce no se marca nunca. */
export function carry(map, o) {
  const m = map.get(nameOf(o))
  if (!m || !o.diffs.length || o.status === 'drop') return { on: o.diffs.map(() => !!m?.all), all: !!m?.all, more: [] }
  const on = o.diffs.map((d) => m.all || m.parts.get(partOf(d)) === true), more = []
  // Al revés cambian las dependencias: un campo que se añadía solo ahora se quita, y con él su índice
  on.forEach((v, i) => { if (v && !m.all) for (const j of along(o.diffs, i, true)) if (!on[j]) { on[j] = true; more.push(o.diffs[j]) } })
  return { on, all: on.every(Boolean), more }
}
/** Las que cambian al marcar o desmarcar la número `i`: marcar arrastra lo que necesita; desmarcar, lo que la necesita. */
export function along(diffs, i, v) {
  const n = needs(diffs), hit = new Set([i])
  for (const k of hit) diffs.forEach((_, j) => { if (v ? n[k].has(j) : n[j].has(k)) hit.add(j) })
  return [...hit]
}
