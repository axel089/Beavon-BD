// Cada recorrido existe, tiene textos y ningún tema de ayuda apunta a uno que no hay
import assert from 'node:assert/strict'
import fs from 'node:fs'
const src = fs.readFileSync('src/tour.js', 'utf8'), help = fs.readFileSync('src/help.js', 'utf8')
const { TOURS } = await import('data:text/javascript,' + encodeURIComponent(src.replace(/^import .*$/gm, '').replace(/export /g, '') + '\nexport { TOURS }'))
const map = Function(`return ${help.match(/const TOUR = (\{.*\})/)[1]}`)()
assert.deepEqual([...new Set(Object.values(map))].sort(), Object.keys(TOURS).sort())
for (const [k, t] of Object.entries(TOURS)) for (const [at, title, text] of t.steps) {
  assert(title && text.length < 260, `${k}: ${title}`)
  assert(!/\bla base\b(?! de datos)/i.test(text), `${k}: ${text}`)
  assert(at === null || Array.isArray(at), k)
}
console.log('recorridos: bien')
