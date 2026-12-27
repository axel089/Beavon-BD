/* Exportar tablas o bases: a un archivo, o a otra base u otro servidor */
import { useEffect, useMemo, useRef, useState } from 'preact/hooks'
import { FilePlus2, Plus } from 'lucide-preact'
import { save } from '@tauri-apps/plugin-dialog'
import { S, call, conn, connect, kindOf, label, loadConns, loadObjects, locked, openTab, reloadDbs, uid, useStore } from './store.js'
import { Badge, ENGINES } from './sidebar.jsx'
import { ProdNote } from './env.jsx'
import { exportData, pickDir, pickSave, spot } from './files.js'
import { background } from './jobs.js'
import { What, chosen, key } from './what.jsx'
import { Btn, Check, Field, Modal, Segmented, Select } from './ui.jsx'
import { num, plural } from './values.js'

const NEW = '\0new' // ninguna base ni conexión puede llamarse así
const SYSTEM = ['information_schema', 'mysql', 'performance_schema', 'sys']
const OUT = [['sql', 'SQL'], ['csv', 'CSV'], ['json', 'JSON'], ['base', 'Otra BD']]
const START = { out: 'sql', db: 'none', tables: 'create', rows: 'insert', exists: 'skip', save: 'file', insert: 1024, restart: false }
const SAVE = [['file', 'Archivo .sql'], ['zip', 'Archivo .sql comprimido en ZIP'], ['dir', 'Carpeta, con un archivo por tabla'], ['clip', 'Portapapeles']]
const EXISTS = {
  skip: 'Las tablas que ya estén en el destino se quedan como están.',
  append: 'Las filas se suman a las que ya hay. Si una clave se repite, no se copia nada.',
}
const TABLES = [['none', 'No crearlas'], ['create', 'Crearlas', { note: 'CREATE' }], ['replace', 'Borrarlas y crearlas', { note: 'DROP + CREATE' }]]
const rowItems = (engine) => [
  ['none', 'Sin datos'], ['insert', 'Insertar', { note: 'INSERT' }],
  ['ignore', 'Insertar solo las que falten', { note: engine === 'mysql' ? 'ON DUPLICATE KEY' : 'ON CONFLICT' }],
  ['replace', 'Insertar y sustituir repetidas', { note: engine === 'mysql' ? 'REPLACE' : 'ON CONFLICT' }],
  ['refill', 'Vaciar e insertar', { note: 'DELETE + INSERT' }],
]
const ROWS = {
  insert: 'Si una clave se repite, se detiene.',
  ignore: 'Las filas cuya clave ya exista se quedan como están.',
  replace: 'Las filas cuya clave ya exista se cambian por las exportadas. Sin clave primaria, solo se insertan.',
  refill: 'Se borran todas las filas de esas tablas antes de insertar.',
}
/** Lo elegido en «Datos», como lo entiende `transfer` cuando las tablas ya existen. */
const AS = { none: 'skip', insert: 'append', ignore: 'missing', replace: 'upsert', refill: 'refill' }
const VERB = { create: 'Se crean', append: 'Se añaden filas a', refill: 'Se vacían y se vuelven a llenar', replace: 'Se borran y se sustituyen', skip: 'Se omiten' }

/** «Borrar» y «Crear» por separado. Valores: none, create, replace (los dos) y drop (solo borrar). */
const Make = ({ label, drop, make, hint, value, onChange }) => {
  const d = value === 'replace' || value === 'drop', c = value === 'replace' || value === 'create'
  const to = (d, c) => onChange(d ? (c ? 'replace' : 'drop') : c ? 'create' : 'none')
  return (
    <div class="field" role="group" aria-label={label}><span>{label}</span>
      <div class="tf-make"><Check checked={d} onChange={(v) => to(v, c)}>{drop}</Check><Check checked={c} onChange={(v) => to(d, v)}>{make}</Check></div>
      {hint && <small>{hint}</small>}</div>
  )
}

const Items = ({ items, verb }) => (
  <ul class="tf-do">{Object.keys(VERB).map((a) => {
    const l = items.filter((i) => i.action === a)
    return l.length > 0 && <li key={a} class={a === 'replace' || a === 'refill' ? 'warn' : ''}><b>{verb[a]} ({num(l.length)})</b><p>{l.map(label).join(', ')}</p></li>
  })}</ul>
)

/** Con destino en un archivo devuelve { path, out, to, table, dbs, parts, view, rows }; la copia a otra base la deja en marcha aquí mismo. */
export function ExportDialog({ id, db, only, view, to, start, sel: sel0, done }) {
  useStore()
  const src = conn(id)
  const [sel, setSel] = useState(() => sel0 ?? (db ? { [db]: only ? new Set(only.map(key)) : true } : {})) // por base: true = entera
  const [target, setTarget] = useState(to ?? '')
  const [base, setBase] = useState(() => (to && conn(to)?.engine === 'sqlite' ? 'main' : ''))
  const [name, setName] = useState(to && to !== id ? db : `${db}_copia`)
  const [o, setO] = useState({ ...START, ...start })
  const put = (p) => { setO({ ...o, ...p }); setError('') }
  const [part, setPart] = useState(!!view) // solo las filas del filtro
  const [typed, setTyped] = useState('')
  const [step, setStep] = useState({ at: 'form' }) // form | check | review
  const [error, setError] = useState('')
  const tab = useRef(uid()).current
  useEffect(() => { if (db && !S.open[id]?.objects[db]) loadObjects(id, db) }, [])

  useEffect(() => { document.querySelector('dialog[open] .foot [data-focus]')?.focus() }, [step.at])

  const picks = chosen(id, sel)
  const at1 = picks.length === 1 ? picks[0] : null // copiar, CSV y JSON son de una sola base
  const from = at1?.db ?? db
  const picked = at1?.list ?? []
  const dst = conn(target)
  const lite = dst?.engine === 'sqlite'
  const other = dst && dst.engine !== src.engine
  const fresh = base === NEW
  const views = picked.filter((o) => o.view)
  const copy = o.out === 'base'
  const wipe = copy ? !!dst && !lite && !fresh && !!base && o.db === 'replace' : o.db === 'replace'
  const anew = wipe || (copy && fresh) // la base empieza vacía: las tablas hay que crearlas
  const tables = anew || (copy && o.tables === 'drop') ? 'create' : o.tables
  const rows = tables === 'drop' ? 'none' : o.rows
  const structure = tables !== 'none', data = rows !== 'none'
  const one = picked.length === 1 ? picked[0] : null
  const filtered = part && !copy && !!one && from === db && key(one) === key(only[0])
  const save1 = o.out === 'sql' && !filtered ? o.save : 'file'
  const flat = o.out === 'csv' || o.out === 'json'

  const conns = useMemo(() => [
    ...S.conns.filter((c) => !c.isar && !(c.id === id && c.engine === 'sqlite')).map((c) => [c.id, c.name, { icon: <Badge engine={c.engine} />, note: S.busy[c.id] ? 'Conectando…' : S.open[c.id] ? '' : 'Sin conectar' }]),
    [NEW, 'Nuevo archivo SQLite…', { icon: FilePlus2 }],
  ], [S.conns, S.open, S.busy])
  const bases = dst && !lite && S.open[target] ? [
    [NEW, 'Nueva base de datos…', { icon: Plus }],
    ...S.open[target].dbs.filter((d) => !(target === id && d === from) && !(dst.engine === 'mysql' && SYSTEM.includes(d.toLowerCase()))).map((d) => [d, d]),
  ] : []

  const exists = tables === 'replace' ? 'replace' : structure && rows === 'insert' ? o.exists : AS[rows]
  const use = (v) => { setTarget(v); setBase(conn(v).engine === 'sqlite' ? 'main' : ''); setName(v === id ? `${from}_copia` : from); setError('') }
  const pick = async (v) => {
    setError('')
    if (v === NEW) {
      const path = await save({ defaultPath: `${src.engine === 'sqlite' ? 'copia' : db}.db`, filters: [{ name: 'SQLite', extensions: ['db', 'sqlite'] }] })
      if (!path) return
      try {
        await call('create_sqlite', { path })
        const c = await call('save_connection', { config: { id: '', name: path.split(/[\\/]/).pop(), engine: 'sqlite', database: path }, password: null })
        await loadConns()
        if (await connect(c.id, null, true)) use(c.id)
      } catch (e) { setError(String(e)) }
      return
    }
    if (S.open[v]) return use(v)
    const c = conn(v)
    // Pedir la contraseña ocupa el sitio de este diálogo: se vuelve a abrir con lo ya elegido
    if (c.engine !== 'sqlite' && !c.save_password) {
      done()
      const ok = await connect(v, null, true)
      return void exportData(id, db, { sel, only, view, to: ok ? v : undefined, start: o })
    }
    if (await connect(v, null, true)) use(v)
  }

  const send = (dry, job = tab) => call('transfer', {
    tab: job, from: { id, db: from }, to: { id: target, db: fresh ? name.trim() : base },
    options: { only: picked.map((o) => [o.schema, o.name]), structure, data, exists, create: anew, drop: wipe, dry },
  })
  const toFile = async () => {
    const name = one?.name ?? (src.engine === 'sqlite' || !at1 ? src.name : from)
    const path = save1 === 'clip' ? '' : await (save1 === 'dir' ? pickDir('Carpeta donde guardar la exportación') : pickSave(name, save1 === 'zip' ? 'zip' : o.out)).catch((e) => void setError(String(e)))
    if (path == null) return
    done({
      path, out: o.out, to: save1, table: one && { db: from, schema: one.schema, name: one.name },
      dbs: picks.map((p) => ({ db: p.db, only: p.all ? [] : p.list.map((x) => [x.schema, x.name]) })),
      parts: { base: src.engine === 'sqlite' ? 'none' : o.db, tables, rows, insert: o.insert, restart: o.restart },
      view: filtered ? view : undefined, rows: filtered ? undefined : one?.rows,
    })
  }
  const review = async () => {
    setTyped('')
    setError('')
    setStep({ at: 'check' })
    try { setStep({ at: 'review', plan: await send(true) }) } catch (e) { setError(String(e)); setStep({ at: 'form' }) }
  }
  const run = () => {
    const at = fresh ? name.trim() : base
    // También si falla: la base nueva pudo quedar creada
    const refresh = async () => {
      if (!S.open[target]) return
      if (anew) await reloadDbs(target)
      dispatchEvent(new CustomEvent('schema-changed', { detail: { id: target, db: at } }))
      for (const i of S.tabs) if (i.kind === 'table' && i.conn === target && i.db === at) dispatchEvent(new CustomEvent('reload-table', { detail: { id: target, db: at, schema: i.schema, name: i.name } }))
    }
    done()
    background({
      kind: 'Copia', title: one ? one.name : `${src.engine === 'sqlite' ? src.name : from} (${plural(picked.length, 'objeto', 'objetos')})`, from: spot(id, from), to: where, conns: [id, target],
      run: (job) => send(false, job).finally(refresh),
      ok: (r) => ({
        text: structure && !data ? 'solo la estructura' : plural(r.rows, ...(['missing', 'upsert'].includes(exists) ? ['fila revisada', 'filas revisadas'] : ['fila copiada', 'filas copiadas'])),
        notes: [...(r.backup ? [`La base de datos anterior está guardada en ${r.backup}`] : []), ...r.notes],
        open: () => openTab({ kind: 'db', conn: target, db: at }),
      }),
    })
  }

  const busy = step.at === 'check'
  const ready = picks.length > 0 && (copy ? picked.length > 0 && dst && !locked(target) && S.open[target] && (fresh ? name.trim() : base) && (structure || data) : flat ? one : filtered || structure || data)
  const items = step.plan?.items ?? []
  const why = tables === 'drop' ? 'Si las tablas se borran y no se crean, no hay dónde insertar.'
    : !data || anew ? undefined
    : tables === 'replace' ? (rows === 'insert' ? undefined : 'Las tablas se crean vacías, así que equivale a insertar.')
    : tables === 'none' ? `Las tablas ya deben existir. ${ROWS[rows]}`
    : rows === 'insert' ? (copy ? undefined : 'Para una base de datos que aún no tenga estas tablas.')
    : `Si una tabla ya existe, se conserva. ${ROWS[rows]}`
  const nothing = step.at === 'review' && items.every((i) => i.action === 'skip')
  const harm = wipe || items.some((i) => i.action === 'replace' || i.action === 'refill')
  const sure = !wipe || typed === base
  const where = dst && `${dst.name}${lite ? '' : `, ${fresh ? name.trim() : base}`}`
  const title = `Exportar ${only?.length === 1 ? only[0].name : !db || picks.length > 1 ? `bases de datos de ${src.name}` : src.engine === 'sqlite' ? src.name : from}`
  const verb = exists === 'missing' ? { ...VERB, append: 'Se añaden las filas que falten a' } : exists === 'upsert' ? { ...VERB, append: 'Se añaden filas, sustituyendo las repetidas, a' } : VERB

  if (step.at === 'review') {
    return (
      <Modal wide title={`Revisar la copia a ${where}`} onClose={() => done()} onSubmit={nothing ? undefined : () => sure && run()}
        foot={<><Btn onClick={() => setStep({ at: 'form' })}>Atrás</Btn><span class="grow" /><Btn data-focus={harm || nothing || undefined} onClick={() => done()}>Cancelar</Btn><Btn kind={harm ? 'dan' : 'pri'} type="submit" disabled={nothing || !sure} data-focus={!harm && !nothing || undefined}>{wipe ? 'Borrar la BD y copiar' : harm ? 'Reemplazar y copiar' : 'Copiar'}</Btn></>}>
        {wipe && <p class="note err" role="alert">Se borra la base de datos {base} entera, también lo que no está en esta copia, y se crea de nuevo. Antes se guarda en un archivo.</p>}
        {harm && !wipe && <p class="note err" role="alert">Se perderá lo que ahora hay en las tablas que se sustituyen{data ? '' : ', y quedarán sin filas'}. Si algo falla a mitad, se recuperan.</p>}
        {nothing && <p class="note">No hay nada que copiar: todo existe ya en el destino. Vuelve atrás y elige añadir filas o reemplazar.</p>}
        <ProdNote id={target} />
        <Items items={items} verb={verb} />
        {step.plan.notes.length > 0 && <><b>Qué cambia al copiar</b><ul class="tf-notes">{step.plan.notes.map((n, i) => <li key={i}>{n}</li>)}</ul></>}
        {wipe && <Field label={`Escribe ${base} para confirmar`}><input value={typed} onInput={(e) => setTyped(e.currentTarget.value)} spellcheck={false} /></Field>}
      </Modal>
    )
  }
  return (
    <Modal help="export" wide title={title} busy={busy} onClose={() => done()} onSubmit={() => ready && (copy ? review() : toFile())}
      foot={<><Btn onClick={() => done()} disabled={busy}>Cancelar</Btn><Btn kind="pri" type="submit" busy={busy} disabled={!ready}>{copy ? 'Revisar' : save1 === 'clip' ? 'Copiar SQL' : save1 === 'dir' ? 'Elegir carpeta' : 'Elegir archivo'}</Btn></>}>
      <div class="tf">
        <div>
          <h3>Qué se exporta</h3>
          <What id={id} db={db} sel={sel} focus={!!only} onChange={(v) => { setSel(v); setError('') }} />
        </div>
        <div>
          <h3>A dónde</h3>
          <Segmented label="Destino" value={o.out} onChange={(out) => put({ out })} items={OUT} />
          {copy && <Field label="Conexión"><Select label="Conexión de destino" value={target} placeholder="Elige una conexión" items={conns} onChange={pick} /></Field>}
          {copy && dst && !lite && <Field label="Base de datos"><Select label="Base de datos de destino" value={base} placeholder="Elige una base de datos" items={bases} onChange={(v) => { setBase(v); put({ db: 'none' }) }} /></Field>}
          {copy && fresh && <Field label="Nombre de la base de datos nueva"><input value={name} spellcheck={false} onInput={(e) => setName(e.currentTarget.value)} /></Field>}
          {copy && picks.length > 1 && <p class="note">Entre servidores se copia una base de datos cada vez: deja marcada solo una.</p>}
          {o.out === 'sql' && !filtered && <Field label="Guardar en" hint={save1 === 'dir' ? 'Se crea una carpeta por base de datos. Para importarla, abre sus archivos por orden de nombre.' : undefined}>
            <Select label="Guardar en" value={o.save} onChange={(v) => put({ save: v })} items={SAVE} /></Field>}
          {view && !copy && one && from === db && key(one) === key(only[0]) && <Check checked={part} onChange={setPart}>Solo las filas que cumplen el filtro</Check>}
          {flat ? !one && <p class="note">CSV y JSON guardan una sola tabla: deja marcada solo una.</p>
            : filtered ? <p class="note">Con el filtro se exportan solo las filas, como INSERT.</p> : <>
              {src.engine !== 'sqlite' && !copy && <Make label="Base de datos" drop="Borrarla antes" make="Crearla" value={o.db} onChange={(v) => put({ db: v === 'drop' ? (o.db === 'replace' ? 'none' : 'replace') : v })}
                hint={o.db === 'replace' ? 'Al importar el archivo se borra la base de datos entera, también lo que no esté en él.' : undefined} />}
              {src.engine === 'postgres' && !copy && picks.length > 1 && save1 !== 'dir' && <p class="note">Un archivo con varias bases de datos de PostgreSQL solo se puede importar con psql. En una carpeta queda cada una aparte.</p>}
              {copy && dst && !lite && !fresh && base && <Field label={`Base de datos ${base}`}>
                <Select label="Base de datos de destino existente" value={o.db === 'replace' ? 'replace' : 'none'} onChange={(v) => put({ db: v })} items={[['none', 'Dejarla como está'], ['replace', 'Borrarla y crearla', { note: 'DROP + CREATE' }]]} /></Field>}
              {copy ? <Field label="Tablas"><Select label="Tablas" value={tables} disabled={anew} onChange={(v) => put({ tables: v })} items={TABLES} /></Field>
                : <Make label="Tablas" drop="Borrarlas antes" make="Crearlas" value={tables} onChange={(v) => put({ tables: v })} />}
              <Field label="Datos" hint={why}><Select label="Datos" value={rows} disabled={tables === 'drop'} onChange={(v) => put({ rows: v })} items={rowItems((copy && dst ? dst : src).engine)} /></Field>
              {!copy && data && <div class="field"><span>Tamaño máximo de cada INSERT</span><label class="tf-kb"><input type="number" min="0" max="1048576" step="1" value={o.insert} aria-label="Tamaño máximo de cada INSERT, en KB"
                onInput={(e) => put({ insert: Math.min(1048576, Math.max(0, Math.trunc(+e.currentTarget.value) || 0)) })} /><span>KB</span></label><small>{o.insert ? 'Con 0 sale un INSERT por fila.' : 'Un INSERT por fila: más lento de importar.'}</small></div>}
              {!copy && src.engine === 'mysql' && (tables === 'create' || tables === 'replace') && <Check checked={o.restart} onChange={(v) => put({ restart: v })}>Quitar el contador AUTO_INCREMENT</Check>}
              {copy && !anew && tables === 'create' && rows === 'insert' && <div class="field"><span>Si la tabla ya existe</span><Segmented label="Si la tabla ya existe" value={o.exists} onChange={(v) => put({ exists: v })} items={[['skip', 'Omitir'], ['append', 'Añadir filas']]} /><small>{EXISTS[o.exists]}</small></div>}
              {!copy && structure && tables !== 'drop' && src.engine !== 'sqlite' && picks.some((p) => p.all) && <p class="dim">Incluye también triggers, procedimientos, funciones y secuencias.</p>}
            </>}
          {copy && other && <p class="note">De {ENGINES[kindOf(src)]} a {ENGINES[dst.engine]} se traducen tablas, tipos, índices y relaciones. Las vistas{views.length ? ` (${views.map((v) => v.name).join(', ')})` : ''}, los triggers y las reglas CHECK no se copian.</p>}
        </div>
        {error && <p class="note err full" role="alert">{error}</p>}
      </div>
    </Modal>
  )
}
