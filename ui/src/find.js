const plain = (s) => s.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase()

/**
 * Lo escrito en un filtro: «;» separa valores, y basta con que coincida uno. En cada uno, varias palabras tienen que estar todas.
 * Entre comillas, o con `exact`, el nombre tiene que ser ese y no solo contenerlo.
 */
export const parse = (q, exact) => plain(q).split(';').map((s) => s.trim()).map((s) => {
  const bare = s.replace(/^"|"$/g, '').trim()
  return exact || /^".+"$/.test(s) ? { is: bare } : { has: bare.split(/[\s.]+/).filter(Boolean) }
}).filter((t) => t.is || t.has?.length)

/** Si alguno de los nombres cumple el filtro. Sin filtro, todo vale. */
export const hit = (terms, ...names) => !terms.length || names.some((n) => { const p = plain(n); return terms.some((t) => (t.is ? p === t.is : t.has.every((w) => p.includes(w)))) })

/** Nombres con los que se puede pedir una tabla: `label` calla el esquema public. */
export const namesOf = (t, label) => [label(t), t.name, ...(t.schema ? [`${t.schema}.${t.name}`] : [])]

/** Texto partido en trozos [texto, coincide]; vacío si no coincide nada. */
export function match(text, terms) {
  const p = plain(text)
  if (p.length !== text.length) return [] // alguna letra cambió de largo: sin resaltar
  const on = Array(text.length).fill(false)
  for (const w of terms.flatMap((t) => (t.is ? [] : t.has))) for (let i = p.indexOf(w); i >= 0; i = p.indexOf(w, i + 1)) on.fill(true, i, i + w.length)
  if (!on.includes(true)) return []
  const out = []
  ;[...on.keys()].forEach((i) => (out.length && out.at(-1)[1] === on[i] ? (out.at(-1)[0] += text[i]) : out.push([text[i], on[i]])))
  return out
}

/**
 * Deja las bases de datos que cumplen `base` y, si hay filtro de tablas, solo las que tienen alguna que cumpla `table`.
 * El nombre de la conexión sirve de base cuando ninguna de las suyas coincide. `more`: tablas que coinciden y no caben en `max`.
 */
export function search(base, table, places, label, max = Infinity) {
  const list = []
  let more = 0, n = 0
  for (const p of places) {
    let own = p.dbs.filter((d) => d.name && hit(base, d.name))
    // «pruebas ventas»: la misma base puede estar en dos conexiones
    if (!own.length && !hit(base, p.name)) own = p.dbs.filter((d) => d.name && hit(base, `${p.name} ${d.name}`))
    const whole = !own.length && hit(base, p.name)
    const dbs = []
    for (const d of whole ? p.dbs : own) {
      if (!table.length) { dbs.push({ ...d, tables: [] }); continue }
      const tables = d.tables.filter((t) => hit(table, ...namesOf(t, label)))
      const fit = tables.slice(0, Math.max(0, max - n))
      n += fit.length; more += tables.length - fit.length
      if (fit.length) dbs.push({ ...d, tables: fit })
    }
    if (dbs.length || (whole && !table.length)) list.push({ ...p, dbs })
  }
  return { list, more }
}
