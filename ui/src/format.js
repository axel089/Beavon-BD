/* Da formato a SQL: una cláusula por línea y sangría en los paréntesis. No toca textos, nombres citados ni comentarios. */
import { lex } from './suggest.js'

const CLAUSE = ['UNION ALL', 'UNION', 'INTERSECT', 'EXCEPT', 'WITH', 'SELECT', 'INSERT INTO', 'INSERT IGNORE INTO', 'INSERT OR REPLACE INTO', 'INSERT OR IGNORE INTO', 'REPLACE INTO', 'UPDATE', 'DELETE FROM', 'VALUES', 'SET', 'FROM', 'WHERE', 'GROUP BY', 'HAVING', 'ORDER BY', 'LIMIT', 'OFFSET', 'RETURNING', 'ON DUPLICATE KEY UPDATE', 'ON CONFLICT', 'WINDOW', 'FOR UPDATE', 'FOR SHARE']
const JOIN = ['LEFT OUTER JOIN', 'RIGHT OUTER JOIN', 'FULL OUTER JOIN', 'INNER JOIN', 'LEFT JOIN', 'RIGHT JOIN', 'FULL JOIN', 'CROSS JOIN', 'NATURAL JOIN', 'STRAIGHT_JOIN', 'JOIN']
const HEADS = [...CLAUSE, ...JOIN].map((s) => s.split(' ')).sort((a, b) => b.length - a.length)
const LIST = new Set(['SELECT', 'SET', 'VALUES', 'RETURNING', 'WITH', 'ON DUPLICATE KEY UPDATE'])
const LOGIC = new Set(['WHERE', 'HAVING', ...JOIN])
const WORDS = new Set(`${[...CLAUSE, ...JOIN].join(' ')} AS ON AND OR NOT IN IS NULL LIKE ILIKE BETWEEN EXISTS CASE WHEN THEN ELSE END DISTINCT ALL ANY ASC DESC USING INTO TRUE FALSE OVER PARTITION BY ROWS RECURSIVE LATERAL FOR DO CREATE TABLE VIEW INDEX DROP ALTER ADD COLUMN DELETE IF PRIMARY KEY UNIQUE DEFAULT CONSTRAINT FOREIGN REFERENCES CASCADE CHECK EXPLAIN ANALYZE GRANT REVOKE TO USE SHOW SEPARATOR INTERVAL`.split(' '))
const FN = new Set(['LEFT', 'RIGHT', 'REPLACE', 'INSERT', 'IF', 'DEFAULT']) // también son funciones
const VERB = new Set(['SELECT', 'INSERT', 'REPLACE', 'UPDATE', 'DELETE', 'WITH', 'VALUES', 'EXPLAIN'])
// Una rutina se escribe a gusto de cada cual: reordenarla podría estropearla más que ayudar
const PROGRAM = /^\s*(create|alter)\s+(or\s+replace\s+|definer\s*=\s*\S+\s+|constraint\s+|temp(orary)?\s+|aggregate\s+)*(procedure|function|trigger|event)\b|^\s*(begin|declare|delimiter|do\s+(\$|language\b))(?!\s*;)/im

export function format(sql, engine, upper = true) {
  if (PROGRAM.test(sql)) return null
  const t = lex(sql, engine)
  const name = (i) => t[i - 1]?.v === '.' || t[i + 1]?.v === '.' || ['FROM', 'JOIN', 'INTO', 'UPDATE'].includes(t[i - 1]?.up)
  const up = (i) => (t[i].k === 'w' && upper && WORDS.has(t[i].up) && (!name(i) || ['LATERAL', 'ON', 'CASCADE', 'SET'].includes(t[i].up)) ? t[i].up : t[i].v)
  let out = '', line = 0 // sangría de la cláusula actual
  const stack = []
  let head = '', fresh = true, between = false, cases = 0
  let verb = '', plain = false // lo que no es una consulta va seguido, sin partir en cláusulas
  const nl = (n) => { out = `${out.replace(/[ \n]+$/, '')}\n${'  '.repeat(n)}`; fresh = true }
  const put = (s, tight) => { if (!fresh && !tight) out += ' '; out += s; fresh = false }
  for (let i = 0; i < t.length; i++) {
    const x = t[i], prev = t[i - 1], next = t[i + 1]
    const touching = prev && prev.to === x.from
    if (x.k === 'c') {
      const same = prev && !sql.slice(prev.to, x.from).includes('\n')
      if (out && !same && !fresh) nl(line + (head ? 1 : 0))
      put(x.v.trimEnd())
      if (!x.v.startsWith('/*') || /^\s*\n/.test(sql.slice(x.to))) nl(line + (head ? 1 : 0))
      continue
    }
    if (!verb) { verb = x.up ?? x.v; plain = x.k === 'w' && !VERB.has(verb) }
    else if (plain && verb === 'CREATE' && !stack.length && (x.up === 'SELECT' || (x.up === 'WITH' && next?.v !== '('))) plain = false
    const { inline } = stack.at(-1) ?? {}
    const fn = x.k === 'w' && FN.has(x.up) && next?.v === '(' && next.from === x.to
    if (x.k === 'w' && !inline && !plain && !fn && prev?.v !== '.' && next?.v !== '.') {
      const h = HEADS.find((w) => w.every((s, j) => t[i + j]?.k === 'w' && t[i + j].up === s))
      // Palabras de cláusula que aquí no empiezan ninguna
      const part = h && ((h[0] === 'FROM' && prev?.up === 'DISTINCT') || (h[0] === 'UPDATE' && prev?.up === 'DO') || (h[0] === 'VALUES' && head === 'ON DUPLICATE KEY UPDATE'))
      if (h && !part && !cases) {
        if (out && !(fresh && out.endsWith(`\n${'  '.repeat(line)}`))) nl(line)
        put(h.map((s, j) => (upper ? s : t[i + j].v)).join(' '))
        head = h.join(' ')
        i += h.length - 1
        between = false
        continue
      }
      if (x.up === 'BETWEEN') between = true
      if (x.up === 'CASE') cases++
      if (x.up === 'END' && cases) cases--
      if ((x.up === 'AND' || x.up === 'OR') && !cases) {
        if (x.up === 'AND' && between) between = false
        else if (LOGIC.has(head)) nl(line + 1)
      }
    }
    if (x.v === '(') {
      const sub = ['SELECT', 'WITH'].includes(next?.up)
      const cols = plain && verb === 'CREATE' && !stack.length && t.slice(0, i).findLast((y) => ['TABLE', 'INDEX', 'VIEW'].includes(y.up))?.up === 'TABLE' && prev?.up !== 'WITH'
      const call = prev && touching && (prev.k === 'n' || (prev.k === 'w' && (!WORDS.has(prev.up) || FN.has(prev.up) || (prev.up === 'VALUES' && head === 'ON DUPLICATE KEY UPDATE'))))
      put('(', call && !cols)
      stack.push({ inline: !sub, cols, line, head, between, cases, plain })
      if (sub) { line += 2; head = ''; cases = 0; plain = false; nl(line) } else if (cols) nl(line + 1)
      else fresh = true
      continue
    }
    if (x.v === ')') {
      const s = stack.pop()
      if (s?.cols) nl(s.line)
      else if (s && !s.inline) nl(s.line + 1)
      if (s) ({ line, head, between, cases, plain } = s)
      put(')', true)
      continue
    }
    if (x.v === ',') { put(',', true); if (stack.at(-1)?.cols || (!inline && !plain && !cases && LIST.has(head))) nl(line + 1); continue }
    if (x.v === ';') {
      if (prev?.v === ';') out = out.trimEnd()
      put(';', true)
      line = 0; head = ''; verb = ''; plain = false; stack.length = 0; cases = 0; between = false
      if (next && !(next.k === 'c' && !sql.slice(x.to, next.from).includes('\n'))) { out += '\n\n'; fresh = true }
      continue
    }
    // Los signos pegados se quedan pegados: a.b, >=, ::, :nombre, @var, -1
    const sign = /^[-+]$/
    const unary = sign.test(prev?.v) && (t[i - 2]?.k === 'w' ? WORDS.has(t[i - 2].up) : !['n', 'd', 's'].includes(t[i - 2]?.k) && ![')', ']'].includes(t[i - 2]?.v))
    const glue = x.v === '.' || prev?.v === '.' || (touching && (
      (prev.k === 'p' && !['(', ',', ')'].includes(prev.v) && ((x.k === 'p' && !(sign.test(x.v) && /[<>=]/.test(prev.v) && next?.v !== '>') && !(x.v === ':' && prev.v !== ':' && next?.k === 'w')) || ':@$?'.includes(prev.v) || unary))
      || x.v === '[' || prev.v === '[' || x.v === ']' || (x.v === ':' && next?.v === ':') || (x.k === 's' && prev.k === 'w' && prev.v.length === 1)
      || /^u&['"]/i.test(sql.slice(x.from - 1, x.from + 2)) || /^u&['"]/i.test(sql.slice(x.from - 2, x.from + 1))))
    put(up(i), glue)
  }
  return out.replace(/[ \t]+$/gm, '').trim()
}
