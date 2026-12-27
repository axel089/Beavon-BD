export const isNull = (v) => v === null || v === undefined
export const isBlob = (v) => v !== null && typeof v === 'object' && 'b' in v
export const isNum = (v) => v !== null && typeof v === 'object' && 'n' in v

/** Texto completo de un valor, tal como se edita o se copia. */
/** Fecha local de un entero en microsegundos desde 1970, como las guarda Isar. */
export const dateOf = (v) => { const d = new Date(Number(textOf(v)) / 1000); return isNull(v) || isNaN(d) ? v : d.toLocaleString('es', { dateStyle: 'medium', timeStyle: 'medium' }) }
export const textOf = (v) => (isNull(v) ? '' : isBlob(v) ? `0x${v.b}` : isNum(v) ? v.n : v)

export const binary = (ty) => /blob|binary|bytea/i.test(ty ?? '')

/** Convierte lo escrito en un valor, conservando el tipo que tenía la celda. */
export function parse(text, was, ty) {
  if (isBlob(was) || binary(ty)) {
    const hex = /^0x([0-9a-f]{2})*$/i.test(text)
      ? text.slice(2).toLowerCase()
      : [...new TextEncoder().encode(text)].map((b) => b.toString(16).padStart(2, '0')).join('')
    return { b: hex, len: hex.length / 2 }
  }
  if (isNum(was) && /^-?\d+(\.\d+)?(e[+-]?\d+)?$/i.test(text.trim())) return { n: text.trim() }
  return text
}

export const equal = (a, b) => JSON.stringify(a ?? null) === JSON.stringify(b ?? null)

export function size(n) {
  if (n == null) return ''
  const u = ['B', 'KB', 'MB', 'GB', 'TB']
  let i = 0
  while (n >= 1024 && i < 4) { n /= 1024; i++ }
  return `${n.toLocaleString('es', { maximumFractionDigits: i ? 1 : 0 })} ${u[i]}`
}
export const num = (n) => (n == null ? '' : Number(n).toLocaleString('es', { useGrouping: true }))
export const plural = (n, one, many) => `${num(n)} ${n === 1 ? one : many}`

/** SQL de una columna de índice sin las comillas de los nombres, para leerlo. */
export const unquoted = (s) => s.replace(/[`"]/g, '')

/** Comparaciones del filtro visual; las claves las entiende `cond_sql` en ddl.rs. */
export const OPS = [
  ['eq', 'es igual a', '='], ['ne', 'es distinto de', '<>'], ['has', 'contiene', "LIKE '%…%'"], ['starts', 'empieza por', "LIKE '…%'"], ['gt', 'es mayor que', '>'],
  ['ge', 'es mayor o igual que', '>='], ['lt', 'es menor que', '<'], ['le', 'es menor o igual que', '<='], ['null', 'es NULL', 'IS NULL'], ['notnull', 'no es NULL', 'IS NOT NULL'],
].map(([v, t, code]) => [v, t, { note: code, code: true }])

const MAGIC = [['89504e47', 'png', 'PNG'], ['ffd8ff', 'jpeg', 'JPG'], ['47494638', 'gif', 'GIF'], ['52494646.{8}57454250', 'webp', 'WebP'], ['424d', 'bmp', 'BMP']].map(([h, t, n]) => [RegExp(`^${h}`), t, n])
/** Tipo y nombre si los bytes son de una imagen que se puede enseñar. */
export function imageOf(v) {
  if (!isBlob(v) || v.len < 24) return
  const m = MAGIC.find(([re]) => re.test(v.b))
  // «BM» son solo dos letras: además tiene que cuadrar el tamaño que dice el archivo
  if (m?.[1] === 'bmp' && parseInt(v.b.slice(4, 12).match(/../g).reverse().join(''), 16) !== v.len) return
  return m && { type: m[1], name: m[2] }
}
/** Dirección con la que se pinta una imagen guardada en bytes o como texto `data:`. */
export function imageUrl(v) {
  if (typeof v === 'string') return /^data:image\/(png|jpe?g|gif|webp|bmp);base64,[\w+/=\s]+$/i.test(v) ? v : undefined
  const k = imageOf(v)
  if (!k || v.b.length < v.len * 2) return
  let s = ''
  for (let i = 0; i < v.b.length; i += 2) s += String.fromCharCode(parseInt(v.b.substr(i, 2), 16))
  return `data:image/${k.type};base64,${btoa(s)}`
}

/** Celdas copiadas de una hoja de cálculo. Las que llevan saltos, tabuladores o comillas vienen entre comillas. */
export function cells(text) {
  text = text.replace(/\r\n?/g, '\n').replace(/\n$/, '')
  const rows = [[]]
  for (let i = 0; ;) {
    const q = text[i] === '"' && /^"((?:[^"]|"")*)"(?=[\t\n]|$)/.exec(text.slice(i))
    let end = i + (q ? q[0].length : 0)
    if (!q) while (end < text.length && text[end] !== '\t' && text[end] !== '\n') end++
    rows.at(-1).push(q ? q[1].replaceAll('""', '"') : text.slice(i, end))
    if (end >= text.length) return rows
    if (text[end] === '\n') rows.push([])
    i = end + 1
  }
}

/** Texto de una hoja de cálculo tal como lo entiende la base: números sin separador de miles y fechas año-mes-día. */
export function sheet(text, ty = '') {
  const t = text.trim()
  if (/int|dec|num|real|doub|float|money/i.test(ty) && !/interval|point/i.test(ty)) {
    if (/^-?\d{1,3}(\.\d{3})+,\d+$/.test(t)) return t.replaceAll('.', '').replace(',', '.')
    if (/^-?\d{1,3}(,\d{3})+\.\d+$/.test(t)) return t.replaceAll(',', '')
    // «1,234» puede ser mil o uno con decimales: se deja igual y lo dice el servidor
    if (/^-?\d+,(\d{1,2}|\d{4,})$/.test(t)) return t.replace(',', '.')
    return t
  }
  const d = /date|timestamp/i.test(ty) && /^(\d{1,2})[/.-](\d{1,2})[/.-](\d{4})(\s.*)?$/.exec(t)
  if (!d) return text
  // Día primero, salvo que así no exista
  const [day, month] = +d[2] > 12 ? [d[2], d[1]] : [d[1], d[2]]
  return `${d[3]}-${month.padStart(2, '0')}-${day.padStart(2, '0')}${d[4] ?? ''}`
}

/** Texto con el que un estado pasa de una ventana a otra; Map y Set van marcados. */
export const wrap = (v) => JSON.stringify(v, (_, x) => (x instanceof Map ? { $map: [...x] } : x instanceof Set ? { $set: [...x] } : x))
export const unwrap = (s) => JSON.parse(s, (_, x) => (x?.$map ? new Map(x.$map) : x?.$set ? new Set(x.$set) : x))

/** Tipo y longitud por separado: «int(11) unsigned» es «int unsigned» y «11». */
export const typeParts = (ty) => { const m = /^([^(]*)\((.*)\)([^()]*)$/.exec(ty ?? ''); return m ? [m[1] + m[3], m[2]] : [ty ?? '', ''] }
/** Los vuelve a juntar: la longitud va antes de «unsigned», «with time zone» o «[]». */
export const typeJoin = (t, len) => { const at = t.search(/\s+(unsigned|signed|zerofill|with|without)\b|\s*\[/i); return !len ? t : at < 0 ? `${t}(${len})` : `${t.slice(0, at)}(${len})${t.slice(at)}` }
const LENGTHS = [
  [/^(n?var)?char\b|^n(var)?char\b|^bpchar\b|^character\b|^(var)?binary\b/i, /^\d+$/, 'Longitud'],
  [/^(var)?bit\b/i, /^\d+$/, 'Longitud'],
  [/^(decimal|numeric|dec|fixed)\b/i, /^\d{1,2}(\s*,\s*-?\d{1,3})?$/, 'Cifras, decimales'],
  [/^float\b/i, /^\d{1,2}$/, 'Cifras, decimales'], // solo la precisión: PostgreSQL no admite float(10,2)
  [/^(enum|set)\b/i, /^'/, 'Valores'],
  [/^(time|timestamp|datetime|timetz|timestamptz|interval)\b/i, /^[0-6]$/, 'Decimales de segundo'],
]
const NAMES = ['varchar', 'char', 'character varying', 'nchar', 'nvarchar', 'bpchar', 'varbinary', 'binary', 'varbit', 'bit', 'decimal', 'numeric', 'fixed', 'float', 'enum', 'set', 'datetime', 'timestamptz', 'timetz', 'interval']
const BARE = /^(\w*text|jsonb?|uuid|date|bool(ean)?|\w*int(eger|\d)?|\w*serial\d?|real|money|\w*blob|bytea|double|float[48]|year|oid|xml|inet|cidr|macaddr8?|ts(vector|query))\b/i
/** Qué se escribe en la longitud de ese tipo; nada si no la lleva. En un tipo que no se conoce se deja escribir. */
export const lengthOf = (t) => LENGTHS.find(([re]) => re.test(t))?.[2] ?? (BARE.test(t) ? '' : 'Longitud')
/** Cambia el tipo y conserva la longitud solo si le vale al nuevo. */
export function retype(ty, next) {
  const [old, len] = typeParts(ty), word = (s) => s.trim().split(/\s/)[0].toLowerCase()
  if (next.includes('(') || !len || word(old) === word(next)) return typeJoin(next, next.includes('(') ? '' : len)
  const k = LENGTHS.find(([re]) => re.test(next))
  // Un nombre a medio escribir aún la conserva; un tipo propio, como «estado», no la hereda
  const half = !BARE.test(next) && NAMES.some((n) => n.startsWith(next.trim().toLowerCase()))
  return typeJoin(next, (k ? k[1].test(len) : half) ? len : '')
}
