import { open, save } from '@tauri-apps/plugin-dialog'
import { S, ask, call, conn, current, newSql, openTab, toast } from './store.js'
import { background } from './jobs.js'
import { openProject } from './projects.jsx'
import { plural } from './values.js'

const EXT = { csv: ['CSV', 'csv'], json: ['JSON', 'json'], sql: ['SQL', 'sql'], zip: ['ZIP', 'zip'], beavon: ['Proyecto de Beavon', 'beavon'] }
const clean = (s) => s.replace(/[\\/:*?"<>|]/g, '_')

export const pickOpen = (name, ...extensions) => open({ multiple: false, filters: [{ name, extensions }] })
export const pickDir = (title) => open({ directory: true, title })
export const pickSave = (name, fmt) => save({ defaultPath: `${clean(name)}.${EXT[fmt][1]}`, filters: [{ name: EXT[fmt][0], extensions: [EXT[fmt][1]] }] })

const wrap = async (f) => { try { await f() } catch (e) { toast(e, 'error') } }

/** Conexión y base, como se nombran en la lista de exportaciones. */
export const spot = (id, db) => (conn(id).engine === 'sqlite' ? conn(id).name : `${conn(id).name}, ${db}`)

/** El navegador solo deja copiar con la ventana delante: si no lo está, espera a que vuelva. */
const clip = async ([n, text]) => {
  if (!document.hasFocus()) await new Promise((r) => addEventListener('focus', r, { once: true }))
  await navigator.clipboard.writeText(text)
  return n
}

/** Abre el diálogo de exportar y deja escribiendo el archivo elegido. `only`: objetos marcados de entrada; `view`: filtro de la pestaña. */
export const exportData = (id, db, props = {}) => wrap(async () => {
  const o = await ask('export', { id, db, ...props })
  if (!o) return
  const { path, out, to, table, dbs, parts, view, rows } = o
  const flat = out !== 'sql' || view
  background({
    kind: 'Exportación', title: table?.name ?? (dbs.length > 1 ? plural(dbs.length, 'base de datos', 'bases de datos') : conn(id).engine === 'sqlite' ? conn(id).name : dbs[0].db), from: dbs.length > 1 ? conn(id).name : spot(id, dbs[0].db), to: to === 'clip' ? 'Portapapeles' : path, conns: [id],
    run: (job) => (flat ? call('export_table', { id, job, table, path, format: out, view: view ?? {}, rows }) : to === 'clip' ? call('dump_text', { id, job, dbs, parts }).then(clip) : call('dump', { id, job, dbs, path, to, parts })),
    ok: (n) => ({ text: !flat && parts.rows === 'none' ? (parts.tables === 'drop' ? 'solo borrar las tablas' : 'solo la estructura') : plural(n, 'fila exportada', 'filas exportadas') + (to === 'clip' ? ', listas para pegar' : '') }),
  })
})

/** `rows`: filas que dio la consulta en pantalla. */
export const exportQuery = (id, db, sql, rows) => wrap(async () => {
  const o = await ask('format', { title: 'Exportar resultado' })
  const path = o && (await pickSave('resultado', o.format))
  if (!path) return
  background({
    kind: 'Exportación', title: 'Resultado de la consulta', from: spot(id, db), to: path, conns: [id],
    run: (job) => call('export_query', { id, job, db, sql, path, format: o.format, target: 'resultado', rows }),
    ok: (n) => ({ text: plural(n, 'fila exportada', 'filas exportadas') }),
  })
})

/** Importa un .sql en la conexión y base elegidas, o lo abre en el editor. */
export const openSqlFile = ({ id, db, path } = {}) => wrap(async () => {
  path ??= await pickOpen('SQL', 'sql', 'txt')
  if (!path) return
  const cur = current()
  const o = await ask('sqlfile', { path, id: id ?? [cur?.conn, ...Object.keys(S.open)].find((x) => x && !conn(x)?.isar) ?? '', db: db ?? cur?.db ?? '' })
  if (o?.go) return openTab({ kind: 'db', conn: o.go.id, db: o.go.db })
  if (o) newSql(o.id, o.db, await call('read_script', { path }), path.split(/[\\/]/).pop())
})

export const openPath = (path) => (/\.beavon$/i.test(path) ? openProject(path) : openSqlFile({ path }))

/** Archivos .sql y proyectos abiertos desde Windows: de uno en uno y sin pisar un diálogo abierto. */
let queue = Promise.resolve()
export const openPending = () => (queue = queue.then(async () => {
  for (const path of await call('opened_files')) {
    while (S.dialog) await new Promise((r) => setTimeout(r, 200))
    await openPath(path)
  }
}).catch((e) => toast(e, 'error')))

export const importCsv = (id, table) => wrap(async () => {
  const path = await pickOpen('CSV', 'csv', 'tsv', 'txt')
  if (!path) return
  const [csv, info] = await Promise.all([call('csv_preview', { path }), call('table_info', { id, table })])
  const n = await ask('csv', { id, table, path, csv, info })
  if (n === undefined) return
  toast(`${plural(n, 'fila importada', 'filas importadas')} en ${table.name}.`)
  dispatchEvent(new CustomEvent('reload-table', { detail: { id, ...table } }))
})
