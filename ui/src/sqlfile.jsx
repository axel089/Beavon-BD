import { useEffect, useRef, useState } from 'preact/hooks'
import { Database, Plus } from 'lucide-preact'
import { listen } from '@tauri-apps/api/event'
import { S, call, conn, connect, locked, reloadDbs, useStore } from './store.js'
import { Badge } from './sidebar.jsx'
import { ProdNote } from './env.jsx'
import { Btn, Field, Modal, Select } from './ui.jsx'
import { plural } from './values.js'

const NEW = '\0nueva'
const OWN = '\0archivo'
const ENGINES = { mysql: 'MySQL o MariaDB', postgres: 'PostgreSQL', sqlite: 'SQLite' }
const size = (n) => (n < 1048576 ? `${Math.max(1, Math.round(n / 1024))} KB` : `${(n / 1048576).toLocaleString('es', { maximumFractionDigits: 1 })} MB`)
const stem = (p) => p.split(/[\\/]/).pop().replace(/\.[^.]*$/, '').replace(/[^\p{L}\p{N}_]+/gu, '_').replace(/^_+|_+$/g, '') || 'importada'

/** Importa un .sql en una base existente o nueva, o lo abre en el editor. Nada se ejecuta sin pulsar Importar. */
export function SqlFile({ path, id: id0, db: db0, done }) {
  useStore()
  const [id, setId] = useState(id0)
  const [db, setDb] = useState(db0)
  const [name, setName] = useState(stem(path))
  const [info, setInfo] = useState(null)
  const [step, setStep] = useState('form') // form | wait | run | end
  const [prog, setProg] = useState(null)
  const [res, setRes] = useState(null)
  const [error, setError] = useState('')
  const target = useRef('')
  const c = conn(id)
  const lite = c?.engine === 'sqlite'
  const on = !!S.open[id]
  const dbs = S.open[id]?.dbs ?? []
  const wrong = info?.engine && c && info.engine !== c.engine
  const own = info?.creates && c?.engine === 'mysql' ? info.creates : null

  useEffect(() => {
    call('sql_file_info', { path }).then((i) => {
      setInfo(i)
      // Sin una conexión pedida, la primera abierta del mismo motor
      if (!id0 && i.engine) { const m = S.conns.find((x) => x.engine === i.engine && !x.isar && S.open[x.id]) ?? S.conns.find((x) => x.engine === i.engine && !x.isar); if (m) pick(m.id) }
    }).catch((e) => setError(String(e)))
    const u = listen('import-progress', ({ payload: p }) => p.id === target.current && setProg(p))
    return () => u.then((f) => f())
  }, [])
  // De entrada, la base que nombra el archivo; si se elige otra, todo se importa en la elegida
  useEffect(() => { setDb((d) => (own ? OWN : d === OWN ? '' : d)) }, [own, id])

  const pick = (v) => {
    const n = conn(v)
    setId(v); setError('')
    setDb(n?.engine === 'sqlite' ? 'main' : S.open[v]?.dbs.includes(n?.database) ? n.database : '')
  }
  const link = async () => {
    setStep('wait')
    if ((await connect(id, null, true)) && !lite && !db) { const d = S.open[id].dbs; if (d.includes(conn(id).database)) setDb(conn(id).database) }
    setStep('form')
  }
  // Una base que el archivo nombra y ya existe se trata como esa base, para que se guarde su versión antes
  const at = lite ? 'main' : db === NEW ? name.trim() : db === OWN ? (dbs.includes(own) ? own : '') : db
  const taken = db === NEW && dbs.includes(name.trim())
  const ready = id && on && !locked(id) && info && !taken && (lite || (db === NEW ? name.trim() : db))

  const run = async () => {
    setError(''); setProg(null); setStep('run')
    target.current = id
    let made = false
    try {
      if (db === NEW) {
        await call('apply', { id, db: '', change: { op: 'create_db', name: at } })
        made = true
      }
      const r = await call('import_sql', { id, db: at, path })
      setRes({ ...r, made })
      setStep('end')
    } catch (e) {
      setError(`${e}${made ? ` La base de datos ${at} quedó creada y vacía.` : ''}`)
      if (made) setDb(at)
      setStep('form')
    }
    await reloadDbs(id)
    const seen = at || own
    if (seen) dispatchEvent(new CustomEvent('schema-changed', { detail: { id, db: seen } }))
    for (const t of S.tabs) if (t.kind === 'table' && t.conn === id && (!seen || t.db === seen)) dispatchEvent(new CustomEvent('reload-table', { detail: { id, db: t.db, schema: t.schema, name: t.name } }))
  }
  const title = path.split(/[\\/]/).pop()

  if (step === 'run') return (
    <Modal title={`Importando ${title}`} busy onClose={() => {}} foot={<Btn onClick={() => call('cancel', { id, tab: `import:${at}` }).catch((e) => setError(String(e)))}>Detener</Btn>}>
      <div class="tf-run" role="status">
        <p><b>{prog ? plural(prog.done, 'sentencia ejecutada', 'sentencias ejecutadas') : 'Preparando la importación'}</b><span>{prog?.total ? `${size(prog.bytes)} de ${size(prog.total)}` : ''}</span></p>
        <div class="tf-bar"><i style={{ transform: `scaleX(${prog?.total ? prog.bytes / prog.total : 0})` }} /></div>
      </div>
      {error && <p class="note err" role="alert">{error}</p>}
    </Modal>
  )
  if (step === 'end') {
    const to = at || (S.open[id]?.dbs.includes(own) ? own : '')
    return (
      <Modal title={res.error ? 'La importación se detuvo' : 'Importación terminada'} onClose={() => done()}
        foot={<>{to && <Btn onClick={() => done({ go: { id, db: to } })}>Abrir la BD</Btn>}<Btn kind="pri" data-focus onClick={() => done()}>Cerrar</Btn></>}>
        <p class={`note ${res.error ? 'err' : 'ok'}`} role="status">{plural(res.done, 'sentencia ejecutada', 'sentencias ejecutadas')}{to ? ` en ${lite ? c.name : to}` : ''}.{res.error && ` ${res.error}`}</p>
        {res.notes?.length > 0 && <ul class="tf-notes">{res.notes.map((n, i) => <li key={i}>{n}</li>)}</ul>}
        {res.error && <p>Lo que se ejecutó antes del error se conserva, salvo lo que el archivo hiciera dentro de una transacción.</p>}
      </Modal>
    )
  }
  return (
    <Modal help="file" title={`Importar ${title}`} busy={step === 'wait'} onClose={() => done()} onSubmit={() => (on ? ready && run() : id && link())}
      foot={<><Btn onClick={() => done({ id, db: at })} disabled={!on}>Abrir en el editor</Btn><span class="grow" /><Btn onClick={() => done()}>Cancelar</Btn>
        {on || !id ? <Btn kind="pri" type="submit" disabled={!ready}>Importar</Btn> : <Btn kind="pri" type="submit" busy={step === 'wait'}>Conectar</Btn>}</>}>
      <p class="dim path">{path}{info ? `, ${size(info.bytes)}` : ''}{info?.engine ? `, hecho para ${ENGINES[info.engine]}` : ''}</p>
      {!S.conns.some((x) => !x.isar) ? <p class="note err">Crea primero una conexión y vuelve a abrir el archivo.</p> : <div class="cols">
        <Field label="Conexión"><Select value={id} onChange={pick} placeholder="Elige una conexión" items={S.conns.filter((x) => !x.isar).map((x) => [x.id, x.name, { icon: <Badge engine={x.engine} />, note: S.open[x.id] ? '' : 'Sin conectar' }])} /></Field>
        {on && !lite && <Field label="Base de datos"><Select value={db} onChange={setDb} placeholder="Elige una base de datos" items={[...(own ? [[OWN, own, { icon: Database, note: 'La del archivo' }]] : []), [NEW, 'Base de datos nueva…', { icon: Plus }], ...dbs.filter((d) => d !== own).map((d) => [d, d, { icon: Database }])]} /></Field>}
      </div>}
      {db === NEW && on && !lite && <Field label="Nombre de la base de datos nueva" hint={taken ? 'Ya existe una base de datos con ese nombre.' : undefined}><input value={name} spellcheck={false} onInput={(e) => setName(e.currentTarget.value)} /></Field>}
      {wrong && <p class="note err" role="alert">El archivo parece hecho para {ENGINES[info.engine]} y esta conexión es {ENGINES[c.engine]}. Es probable que falle.</p>}
      {locked(id) ? <p class="note err">{locked(id)}: no se puede importar en ella.</p> : on && <ProdNote id={id} />}
      {error && <p class="note err" role="alert">{error}</p>}
      {on && db && db !== NEW && (db === OWN && !dbs.includes(own) ? <p>El archivo crea la base de datos {own} e importa todo en ella.</p> : <p>Al importarlo, el archivo puede crear, modificar o borrar datos de esa base de datos.</p>)}
    </Modal>
  )
}
