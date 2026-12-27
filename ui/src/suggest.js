/* Qué proponer en una posición del editor. Sin interfaz ni red: todo llega por parámetros. */

/** Palabras que un nombre no puede usar sin comillas en alguno de los motores; citar de más no hace daño. */
const RESERVED = new Set('add all alter analyze and any array as asc between both by call cascade case change character check collate column condition constraint continue convert create cross cube current_date current_time current_timestamp current_user cursor database databases declare default delayed delete desc describe distinct div do drop dual each else end escape exists explain false fetch float for force foreign from full fulltext function generated grant group grouping groups having if ignore in index initially inner insert int integer intersect interval into is isnull join key keys kill lateral leading left like limit lines load localtime localtimestamp lock long loop match natural no not notnull null of offset on only optimize option or order out outer over overlaps partition placing primary procedure range rank read recursive references release rename repeat replace require restrict return returning revoke right row row_number rows schema select separator set show similar some sql starting symmetric system table terminated then to trailing trigger true undo union unique unlock unsigned update usage use user using values varchar variadic verbose virtual when where while window with write xor'.split(' '))

const COMMON = 'abs avg cast ceil coalesce concat count dense_rank exp first_value floor lag last_value lead ln lower ltrim max min mod nth_value ntile nullif power rank replace round row_number rtrim sign sqrt substring sum trim upper'
const FUNCTIONS = {
  mysql: `${COMMON} adddate char_length concat_ws convert curdate curtime date date_add date_format date_sub datediff day dayname dayofweek find_in_set format from_unixtime greatest group_concat hour if ifnull instr json_array json_arrayagg json_contains json_extract json_object json_unquote last_day last_insert_id least left length locate lpad md5 minute month monthname now rand regexp_replace repeat reverse right rpad second sha2 str_to_date substring_index sysdate time timestampdiff truncate unix_timestamp uuid version week weekday year`,
  postgres: `${COMMON} age array_agg array_length bool_and bool_or char_length clock_timestamp concat_ws date_part date_trunc extract format gen_random_uuid generate_series greatest initcap json_agg json_build_object jsonb_agg jsonb_build_object jsonb_set least left length lpad make_date md5 now position random regexp_matches regexp_replace repeat reverse right row_to_json rpad split_part string_agg string_to_array strpos to_char to_date to_json to_jsonb to_number to_timestamp trunc unnest version`,
  sqlite: `${COMMON} changes char date datetime format glob group_concat hex ifnull iif instr json json_array json_each json_extract json_group_array json_group_object json_object julianday last_insert_rowid length printf quote random strftime substr time total typeof unicode unixepoch`,
}
export const functions = (engine) => FUNCTIONS[engine].split(' ')

const quote = (engine, s) => (engine === 'mysql' ? `\`${s.replaceAll('`', '``')}\`` : `"${s.replaceAll('"', '""')}"`)
/** El nombre, con las comillas del motor solo si las pide. */
export const name = (engine, s) => (/^[\p{L}_][\p{L}\p{N}_$]*$/u.test(s) && !RESERVED.has(s.toLowerCase()) && (engine !== 'postgres' || s === s.toLowerCase()) ? s : quote(engine, s))

/** Piezas del texto: w palabra, n nombre citado, s texto, c comentario, 0 número, p signo. */
export function lex(s, engine) {
  const my = engine === 'mysql'
  const re = new RegExp([
    `(?<c>--${my ? '(?=\\s|$)' : ''}[^\\n]*|${my ? '#[^\\n]*|' : ''}/\\*[^]*?(?:\\*/|$))`,
    `(?<s>'(?:[^'${my ? '\\\\]|\\\\[^]' : ']'}|'')*(?:'|$)${my ? '|"(?:[^"\\\\]|\\\\[^]|"")*(?:"|$)' : ''}${engine === 'postgres' ? '|\\$(?<tag>\\w*)\\$[^]*?(?:\\$\\k<tag>\\$|$)' : ''})`,
    `(?<n>${my ? '' : '"(?:[^"]|"")*(?:"|$)|'}${engine === 'postgres' ? '(?!)' : '`(?:[^`]|``)*(?:`|$)'}${engine === 'sqlite' ? '|\\[[^\\]]*(?:\\]|$)' : ''})`,
    '(?<w>[\\p{L}_][\\p{L}\\p{N}_$]*)', '(?<d>\\d[\\w.]*)', '(?<p>\\S)',
  ].join('|'), 'gu')
  return [...s.matchAll(re)].map((m) => {
    const k = Object.keys(m.groups).find((g) => g !== 'tag' && m.groups[g] !== undefined)
    const v = m[0], q = k === 'n' ? (v[0] === '[' ? ']' : v[0]) : ''
    const shut = q && v.length > 1 && v.at(-1) === q
    return { k, v, from: m.index, to: m.index + v.length, up: k === 'n' ? '' : v.toUpperCase(), shut, id: q ? v.slice(1, shut ? -1 : undefined).replaceAll(q + q, q) : k === 'w' ? v : null }
  })
}

const NOT_ALIAS = new Set('WHERE GROUP HAVING ORDER UNION INTERSECT EXCEPT LIMIT OFFSET FETCH FOR ON USING JOIN INNER LEFT RIGHT FULL CROSS NATURAL STRAIGHT_JOIN SET VALUES VALUE SELECT WINDOW RETURNING FORCE USE IGNORE PARTITION WITH ADD DROP MODIFY CHANGE RENAME ALTER DEFAULT'.split(' '))
const TABLE = new Set(['FROM', 'JOIN', 'STRAIGHT_JOIN', 'UPDATE', 'INTO', 'TABLE', 'DESCRIBE'])
const OUT = new Set(['SELECT', 'WHERE', 'GROUP', 'ORDER', 'HAVING', 'SET', 'LIMIT', 'VALUES', 'RETURNING', 'WINDOW'])
const NEXT = ['JOIN', 'INNER JOIN', 'LEFT JOIN', 'RIGHT JOIN', 'CROSS JOIN', 'WHERE', 'GROUP BY', 'ORDER BY', 'LIMIT', 'SET', 'UNION', 'VALUES']

/** Tablas de un tramo sin entrar en paréntesis. `wait`: el tramo acaba donde toca escribir una tabla; `named`: acaba justo tras una sin alias. */
function refsOf(t) {
  const refs = []
  let from = false, wait = false, named = false
  for (let i = 0; i < t.length; i++) {
    const x = t[i]
    named = false
    if (TABLE.has(x.up)) { from = wait = true; continue }
    if (x.up === ',') { wait = from; continue }
    if (OUT.has(x.up)) { from = wait = false; continue }
    if (!wait) { if (x.up === '(') i = skip(t, i); continue }
    if (['ONLY', 'LATERAL', 'IF', 'NOT', 'EXISTS'].includes(x.up)) continue
    let path = []
    if (x.up === '(') i = skip(t, i)
    else if (x.id != null) { path = [x.id]; while (t[i + 1]?.v === '.' && t[i + 2]?.id != null) { path.push(t[i + 2].id); i += 2 } } else continue
    if (t[i + 1]?.v === '.') { wait = true; continue }
    wait = false
    let alias = null
    if (t[i + 1]?.up === 'AS') i++
    if (t[i + 1]?.id != null && !NOT_ALIAS.has(t[i + 1].up)) alias = t[++i].id
    refs.push({ path, alias: alias ?? path.at(-1), at: x.from })
    named = !alias
  }
  return { refs, wait, named }
}
/** Índice del paréntesis que cierra el de `i`. */
function skip(t, i) {
  for (let d = 0; i < t.length; i++) if (t[i].v === '(') d++; else if (t[i].v === ')' && !--d) return i
  return t.length
}

/**
 * tables: tablas de la base actual, `{ schema, name, view, cols: [[nombre, tipo]], fks }`. other: las de otras bases ya cargadas, por nombre.
 * Devuelve null o `{ from, options, eat, words, load }`: `eat` caracteres de cierre a sustituir, `words` si caben palabras del motor, `load` la base que falta por cargar.
 */
export function suggest({ text, pos, engine, db, tables, dbs = [], other = {}, explicit = false }) {
  // shortcut: solo se mira la zona del cursor; una sentencia de más de 20.000 caracteres puede perder sus alias
  const base = Math.max(0, pos - 20000)
  const all = lex(text.slice(base, pos + 20000), engine)
  const p = pos - base
  const cur = all.find((x) => x.from < p && p <= x.to)
  if (cur && (cur.k === 'd' || (cur.k === 's') || (cur.k === 'c' && (p < cur.to || !cur.v.endsWith('*/'))) || (cur.shut && p === cur.to))) return null
  const part = cur?.id != null ? cur : null
  const toks = all.filter((x) => x.k !== 'c')
  let a = 0, z = toks.length
  for (let i = 0; i < toks.length; i++) if (toks[i].v === ';') { if (toks[i].to <= p) a = i + 1; else { z = i; break } }
  const st = toks.slice(a, z)
  const at = st.filter((x) => x.to <= p && x !== part).length // piezas antes del cursor
  const before = st.slice(0, at)
  const prev = before.at(-1), quoted = part?.k === 'n'
  const from = base + (part ? part.from : p)

  const same = (x, y) => x?.toLowerCase() === y?.toLowerCase()
  const ctes = st.filter((x, i) => { let j = i + 1; if (st[j]?.v === '(') j = skip(st, j) + 1; return x.id != null && st[j]?.up === 'AS' && st[j + 1]?.v === '(' }).map((x) => x.id)
  let load = null
  const inDb = (d) => { if (same(d, db)) return tables; const k = Object.keys(other).find((o) => same(o, d)); if (!k) load = dbs.find((o) => same(o, d)) ?? load; return other[k] ?? [] }
  const find = (path) => {
    const n = path.at(-1), q = path.at(-2)
    if (!q && ctes.some((c) => same(c, n))) return null
    const list = engine === 'mysql' && q ? inDb(q) : tables
    const hits = list.filter((t) => same(t.name, n) && (engine !== 'postgres' || !q || same(t.schema, q)))
    return hits.find((t) => t.schema === 'public') ?? hits[0] ?? null
  }

  // Del paréntesis más cercano hacia fuera: una subconsulta también ve las tablas de la que la contiene
  const scopes = []
  for (let lo = at, hi = at; ;) {
    for (let d = 0; lo > 0; lo--) { const v = st[lo - 1].v; if (v === ')') d++; else if (v === '(' && !d--) break }
    for (let d = 0; hi < st.length; hi++) { const v = st[hi].v; if (v === '(') d++; else if (v === ')' && !d--) break }
    let s = lo, e = hi
    for (let i = lo, d = 0; i < hi; i++) { const x = st[i]; if (x.v === '(') d++; else if (x.v === ')') d--; else if (!d && ['UNION', 'INTERSECT', 'EXCEPT'].includes(x.up)) { if (i < at) s = i + 1; else { e = i; break } } }
    // Lo que se está escribiendo no es todavía una tabla ni un alias
    scopes.push({ ...refsOf(st.slice(s, e).filter((x) => x !== part)), here: refsOf(st.slice(s, Math.min(e, at))) })
    if (!lo) break
    lo--; hi++
  }
  const refs = scopes.flatMap((s) => s.refs).map((r) => ({ ...r, table: r.path.length ? find(r.path) : null }))
  const { here } = scopes[0]

  const options = []
  const add = (label, apply, type, detail, boost = 0) => options.push({ label: quoted ? apply : label, apply, type, detail, boost })
  const cite = (s) => (quoted ? quote(engine, s) : name(engine, s))
  const done = (words = false) => ({ from, options, eat: quoted && part.shut ? 1 : 0, words: words && !quoted, load })
  const columns = (t, detail) => t.cols.forEach(([c, ty], i) => add(c, cite(c), 'property', detail ?? ty, 3 - i / 1000))
  const listTables = (list, bare, close = []) => list.forEach((t) => {
    const s = !bare && t.schema && t.schema !== 'public' ? `${t.schema}.` : ''
    add(s + t.name, (s && `${name(engine, t.schema)}.`) + cite(t.name), 'class', close.includes(t) ? 'relacionada' : t.view ? 'vista' : 'tabla', close.includes(t) ? 9 : 2)
  })

  if (prev?.v === '.') {
    const path = []
    for (let i = before.length - 1; before[i]?.v === '.' && before[i - 1]?.id != null; i -= 2) path.unshift(before[i - 1].id)
    if (!path.length) return null
    const ref = path.length === 1 && refs.find((r) => same(r.alias, path[0]))
    const t = ref ? ref.table : find(path)
    if (t && !here.wait) columns(t)
    if (path.length === 1 && !ref) {
      if (engine === 'mysql' && dbs.some((d) => same(d, path[0]))) listTables(inDb(path[0]), true)
      if (engine === 'postgres') listTables(tables.filter((x) => same(x.schema, path[0])), true)
    }
    return options.length || load ? done() : null
  }
  if (!before.length) return part && !quoted ? done(true) : null
  if (prev.up === 'AS') return null

  const fits = (fk, t) => same(fk.table, t.name) && (engine === 'sqlite' || same(fk.schema, engine === 'mysql' ? (t.db ?? db) : t.schema))
  if (here.wait) {
    const close = prev.up === 'JOIN' ? refs.flatMap(({ table: t }) => (t ? tables.filter((x) => t.fks.some((f) => fits(f, x)) || x.fks.some((f) => fits(f, t))) : [])) : []
    if (!part && !explicit && !close.length) return null
    listTables(tables, false, close)
    for (const c of ctes) add(c, cite(c), 'class', 'WITH', 3)
    if (engine === 'mysql') for (const d of dbs) add(d, cite(d), 'namespace', 'base de datos')
    if (engine === 'postgres') for (const s of new Set(tables.map((t) => t.schema))) add(s, cite(s), 'namespace', 'esquema')
    return done()
  }

  // Condiciones que salen de las llaves foráneas entre la última tabla y las anteriores
  const joins = () => {
    const seen = here.refs.map((r) => ({ ...r, table: r.path.length ? find(r.path) : null })).filter((r) => r.table)
    const last = seen.at(-1)
    if (!last || last.at !== here.refs.at(-1).at) return []
    const cond = (x, y, f) => f.cols.map((c, i) => `${name(engine, x.alias)}.${name(engine, c)} = ${name(engine, y.alias)}.${name(engine, f.refs[i])}`).join(' AND ')
    return [...new Set(seen.slice(0, -1).reverse().flatMap((r) => [...last.table.fks.filter((f) => fits(f, r.table)).map((f) => cond(last, r, f)), ...r.table.fks.filter((f) => fits(f, last.table)).map((f) => cond(r, last, f))]))]
  }
  const joined = before.findLast((x) => ['JOIN', 'ON', 'USING', 'WHERE', 'SELECT'].includes(x.up))?.up === 'JOIN'
  if (prev.up === 'ON') for (const c of joins()) add(c, c, 'text', 'relación', 20)
  if (!part && !explicit) return options.length ? done() : null
  if (joined && here.refs.length && part && /^on?$/i.test(part.v)) {
    for (const c of joins()) add(`ON ${c}`, `ON ${c}`, 'text', 'relación', 20)
    add('ON', 'ON', 'keyword')
    return done()
  }
  // Tras el nombre de la tabla se escribe su alias: una sugerencia ahí se aceptaría sin querer
  if (here.named) {
    if (part && part.v.length < 2 && !explicit) return null
    for (const w of NEXT) add(w, w, 'keyword')
    return done()
  }
  // «INSERT INTO tabla (»: solo sus columnas
  let k = before.findLastIndex((x) => x.v === '(') - 1
  while (before[k]?.id != null && before[k - 1]?.v === '.') k -= 2
  const into = scopes.length > 1 && !here.refs.length && before[k - 1]?.up === 'INTO'
  const seen = new Map()
  for (const r of refs) if (r.table) for (const [c] of r.table.cols) seen.set(c, (seen.get(c) ?? 0) + 1)
  for (const r of refs) {
    if (!r.table) { if (r.alias) add(r.alias, cite(r.alias), 'class', 'consulta', 1); continue }
    r.table.cols.forEach(([c, ty], i) => {
      const twice = seen.get(c) > 1 && !quoted
      add(twice ? `${r.alias}.${c}` : c, (twice ? `${name(engine, r.alias)}.` : '') + cite(c), 'property', refs.length > 1 ? r.alias : ty, 3 - i / 1000)
    })
    if (!into) add(r.alias, cite(r.alias), 'class', r.alias === r.table.name ? 'tabla' : r.table.name, 1)
  }
  if (into) return done()
  if (!refs.length && !quoted) {
    const cols = new Map()
    for (const t of tables) for (const [c] of t.cols) cols.set(c, cols.has(c) ? 'varias tablas' : t.name)
    for (const [c, t] of cols) add(c, cite(c), 'property', t, 1)
  }
  return done(true)
}
