import { useEffect, useMemo, useState } from 'preact/hooks'
import { KeyRound, Link2, Plus, Trash2 } from 'lucide-preact'
import { S, call, label, long } from './store.js'
import { ConnDialog, Password, Risk, Trust } from './conndialog.jsx'
import { ProdNote } from './env.jsx'
import { AutoDialog } from './autodialog.jsx'
import { ExportDialog } from './transfer.jsx'
import { SettingsDialog } from './settings.jsx'
import { SqlFile } from './sqlfile.jsx'
import { FavoriteDialog } from './library.jsx'
import { ProjectDialog } from './projects.jsx'
import { SimulateDialog } from './simulate.jsx'
import { NewDialog, RunDialog } from './programs.jsx'
import { CareDialog } from './server.jsx'
import { PassDialog, UserDialog } from './users.jsx'
import { Btn, Check, Combo, Field, IconBtn, Modal, Segmented, Select } from './ui.jsx'
import { OPS, imageUrl, isBlob, lengthOf, retype, textOf, typeJoin, typeParts, unquoted } from './values.js'

const Cancel = ({ done, busy }) => <Btn onClick={() => done()} disabled={busy}>Cancelar</Btn>
const Confirm = ({ id, title, text, action, danger, done }) => (
  <Modal title={title} onClose={() => done()} onSubmit={() => done(true)} foot={<><Cancel done={done} /><Btn kind={danger ? 'dan' : 'pri'} type="submit">{action}</Btn></>}>{text.split('\n').map((t) => <p key={t}>{t}</p>)}<ProdNote id={id} /></Modal>
)

function Prompt({ title, label: l, value = '', action, done }) {
  const [v, setV] = useState(value)
  return (
    <Modal title={title} onClose={() => done()} onSubmit={() => v.trim() && done(v.trim())} foot={<><Cancel done={done} /><Btn kind="pri" type="submit" disabled={!v.trim()}>{action}</Btn></>}>
      <Field label={l}><input value={v} onInput={(e) => setV(e.currentTarget.value)} spellcheck={false} /></Field>
    </Modal>
  )
}

/** Valores para los `:nombre` de una consulta, con los de la última vez. */
function Params({ names, last, done }) {
  const [v, setV] = useState(() => Object.fromEntries(names.map((n) => [n, last.get(n) ?? ''])))
  const [none, setNone] = useState(() => new Set(names.filter((n) => last.get(n) === null)))
  const flip = (n) => { const s = new Set(none); s.has(n) ? s.delete(n) : s.add(n); setNone(s) }
  return (
    <Modal help="params" title="Valores de la consulta" onClose={() => done()} onSubmit={() => done(Object.fromEntries(names.map((n) => [n, none.has(n) ? null : v[n]])))} foot={<><Cancel done={done} /><Btn kind="pri" type="submit">Continuar</Btn></>}>
      {names.map((n) => <div class="pfield" key={n}><Field label={n}><input value={none.has(n) ? '' : v[n]} disabled={none.has(n)} placeholder={none.has(n) ? 'NULL' : ''} spellcheck={false} onFocus={(e) => e.currentTarget.select()} onInput={(e) => setV({ ...v, [n]: e.currentTarget.value })} /></Field><Check checked={none.has(n)} onChange={() => flip(n)}>NULL</Check></div>)}
      <p class="dim">Escríbelos sin comillas: se ponen solas.</p>
    </Modal>
  )
}

function Duplicate({ name, from, taken, done }) {
  const [v, setV] = useState(name)
  const [rows, setRows] = useState(true)
  const used = taken.has(v.trim())
  return (
    <Modal help="duplicate" title={`Duplicar ${from}`} onClose={() => done()} onSubmit={() => v.trim() && !used && done({ name: v.trim(), rows })} foot={<><Cancel done={done} /><Btn kind="pri" type="submit" disabled={!v.trim() || used}>Revisar SQL</Btn></>}>
      <Field label="Nombre de la copia" hint={used ? 'Ya existe una tabla con ese nombre.' : undefined}><input value={v} spellcheck={false} onInput={(e) => setV(e.currentTarget.value)} /></Field>
      <Check checked={rows} onChange={setRows}>Copiar también las filas</Check>
      <p class="dim">Se copian los campos y los índices. Los triggers no.</p>
    </Modal>
  )
}

function FilterBy({ col, ty, value, done }) {
  const [op, setOp] = useState('eq')
  const [v, setV] = useState(value)
  return (
    <Modal title={`Filtrar por ${col}`} onClose={() => done()} onSubmit={() => done({ op, value: v })} foot={<><Cancel done={done} /><Btn kind="pri" type="submit">Filtrar</Btn></>}>
      <div class="cols">
        <Field label={`${col} (${ty})`}><Select value={op} onChange={setOp} items={OPS} /></Field>
        {!op.endsWith('null') && <Field label="Valor"><input value={v} data-focus onFocus={(e) => e.currentTarget.select()} onInput={(e) => setV(e.currentTarget.value)} spellcheck={false} /></Field>}
      </div>
    </Modal>
  )
}

/** Muestra el SQL exacto antes de ejecutarlo. */
function SqlReview({ id, title, action, danger, type, note, sql, run, done }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState(null)
  const [typed, setTyped] = useState('')
  const go = async () => {
    if (type && typed !== type) return
    setBusy(true)
    try { await run(); done(true) } catch (e) { setError(String(e)); setBusy(false) }
  }
  return (
    <Modal help="review" title={title} onClose={() => done()} busy={busy} onSubmit={go} foot={<><Cancel done={done} busy={busy} /><Btn kind={danger ? 'dan' : 'pri'} type="submit" busy={busy} disabled={type && typed !== type}>{action}</Btn></>}>
      <p>{danger ? 'Esta acción no se puede deshacer. Se ejecutará:' : 'Se ejecutará:'}</p>
      <pre class="code">{sql.join(';\n')};</pre>
      {note && <p>{note}</p>}
      <ProdNote id={id} />
      {type && <Field label={`Escribe ${type} para confirmar`}><input value={typed} onInput={(e) => setTyped(e.currentTarget.value)} spellcheck={false} /></Field>}
      {error && <p class="note err" role="alert">{error}</p>}
    </Modal>
  )
}

const FORMATS = [['csv', 'CSV'], ['json', 'JSON'], ['sql', 'SQL']]
/** Formato para el resultado de una consulta. */
function Format({ title, done }) {
  const [f, setF] = useState('csv')
  return (
    <Modal title={title} onClose={() => done()} onSubmit={() => done({ format: f })} foot={<><Cancel done={done} /><Btn kind="pri" type="submit">Elegir destino</Btn></>}>
      <Segmented label="Formato" value={f} onChange={setF} items={FORMATS} />
      <p class="dim">Se exportan todas las filas, no solo las visibles.</p>
    </Modal>
  )
}

function Csv({ id, table, path, csv, info, done }) {
  const cols = info.columns.filter((c) => !c.generated)
  const [map, setMap] = useState(csv.headers.map((h) => cols.find((c) => c.name.toLowerCase() === h.trim().toLowerCase())?.name ?? ''))
  const [empty, setEmpty] = useState(true)
  const [state, setState] = useState({})
  const used = map.filter(Boolean)
  const twice = new Set(used).size !== used.length
  const go = async () => {
    setState({ busy: true })
    try {
      const n = await long(`Importando en ${table.name}.`, id, (job) => call('import_csv', { id, job, table, path, map, emptyNull: empty }))
      n === undefined ? setState({}) : done(n)
    } catch (e) { setState({ error: String(e) }) }
  }
  return (
    <Modal help="csv" wide title={`Importar CSV en ${table.name}`} onClose={() => done()} busy={state.busy} onSubmit={go}
      foot={<>{state.busy ? <Btn onClick={() => S.toasts.findLast((t) => t.stop)?.stop()}>Detener</Btn> : <Cancel done={done} />}<Btn kind="pri" type="submit" busy={state.busy} disabled={!used.length || twice}>Importar</Btn></>}>
      <div class="scroll"><table class="plain">
        <thead><tr><th>Campo del archivo</th><th>Primer valor</th><th>Columna de destino</th></tr></thead>
        <tbody>{csv.headers.map((h, i) => (
          <tr key={i}><td>{h}</td><td class="dim">{csv.rows[0]?.[i] ?? ''}</td><td>
            <Select label={`Destino de ${h}`} value={map[i]} onChange={(v) => setMap(map.map((m, j) => (j === i ? v : m)))} items={[['', 'No importar'], ...cols.map((c) => [c.name, c.name, { note: c.ty }])]} /></td></tr>
        ))}</tbody>
      </table></div>
      <Check checked={empty} onChange={setEmpty}>Tratar los campos vacíos como NULL</Check>
      {twice && <p class="note err">Hay dos campos con la misma columna de destino.</p>}
      <ProdNote id={id} />
      {state.error && <p class="note err" role="alert">{state.error}</p>}
    </Modal>
  )
}

/** Valor completo de una celda, con sangría si es JSON. */
function ValueDialog({ col, value, editable, partial, done }) {
  const cut = partial || isBlob(value) && value.b.length < value.len * 2
  const start = textOf(value)
  const [v, setV] = useState(start)
  const json = useMemo(() => { try { return typeof JSON.parse(v) === 'object' ? JSON.stringify(JSON.parse(v), null, 2) : null } catch { return null } }, [v])
  const can = editable && !cut
  const img = useMemo(() => imageUrl(value), [])
  const [see, setSee] = useState(!!img)
  const [dim, setDim] = useState('')
  return (
    <Modal wide title={col.name} onClose={() => done()} onSubmit={() => (can ? done(v) : done())} foot={
      <>{json && can && json !== v && <Btn onClick={() => setV(json)}>Dar formato</Btn>}{img && <Segmented label="Ver como" value={see ? 'img' : 'text'} onChange={(x) => setSee(x === 'img')} items={[['img', 'Imagen'], ['text', 'Contenido']]} />}<span class="grow" />
        <Btn onClick={() => navigator.clipboard.writeText(v)}>Copiar</Btn>{can && !see ? <Btn kind="pri" type="submit">Aplicar</Btn> : <Btn kind="pri" type="submit">Cerrar</Btn>}</>
    }>
      {see ? <div class="pic"><img src={img} alt={`Imagen de ${col.name}`} onLoad={(e) => setDim(`, ${e.currentTarget.naturalWidth} × ${e.currentTarget.naturalHeight} px`)} onError={() => setSee(false)} /></div> : <textarea class="value" data-focus value={v} readOnly={!can} onInput={(e) => setV(e.currentTarget.value)} spellcheck={false} aria-label={col.name} />}
      <p class="dim">{col.ty}{see && dim}{cut ? '. Se muestra solo el principio del valor.' : ''}</p>
    </Modal>
  )
}

const TYPES = {
  mysql: ['int', 'bigint', 'tinyint(1)', 'varchar(255)', 'text', 'decimal(10,2)', 'double', 'date', 'datetime', 'timestamp', 'json', 'blob', "enum('a','b')"],
  postgres: ['integer', 'bigint', 'text', 'varchar(255)', 'boolean', 'numeric(10,2)', 'double precision', 'date', 'timestamptz', 'timestamp', 'uuid', 'jsonb', 'bytea'],
  sqlite: ['INTEGER', 'TEXT', 'REAL', 'NUMERIC', 'BLOB'],
}
const engineOf = (id) => S.conns.find((c) => c.id === id).engine
export const blank = (engine) => ({ name: '', ty: { mysql: 'varchar(255)', postgres: 'text', sqlite: 'TEXT' }[engine], nullable: true, default: null, auto: false, comment: '', pk: false })

const pks = (t) => t.columns.filter((c) => c.pk)
const fkName = (used, table, c) => {
  let n = `fk_${table}_${c}`.slice(0, 58)
  for (let i = 2; used.has(n); i++) n = `fk_${table}_${c}`.slice(0, 55) + `_${i}`
  used.add(n)
  return n
}
const fkNames = (tables) => new Set((tables ?? []).flatMap((t) => t.fks.map((f) => f.name)))
/** Un campo que ya nace apuntando a otra tabla: toma el tipo de su clave y, si no tiene nombre propio, uno como «clientes_id». */
const point = (c, to, others) => {
  const free = !c.name.trim() || c.name === c.named
  if (!to) return { ...c, to, name: free ? '' : c.name, collation: undefined }
  const [far] = pks(to), base = `${to.name}_${far.name}`
  let named = base
  for (let i = 2; others.some((n) => n.toLowerCase() === named.toLowerCase()); i++) named = `${base}_${i}`
  return { ...c, to, named, name: free ? named : c.name, ty: far.ty, collation: far.collation, auto: false, default: null }
}
const plainCol = ({ to, named, ...c }) => c
const linkOf = (c, table, schema, used) => ({ name: fkName(used, table, c.name), columns: [c.name], ref_schema: c.to.schema === schema ? '' : c.to.schema, ref_table: c.to.name, ref_columns: [pks(c.to)[0].name], on_delete: 'NO ACTION', on_update: '' })
function useTables(id, db, skip) {
  const [tables, setTables] = useState(null)
  const [error, setError] = useState('')
  useEffect(() => { if (!skip) call('diagram', { id, db }).then(setTables, (e) => setError(String(e))) }, [])
  return [tables, error]
}
/** Tabla a la que apunta un campo. Solo salen las de clave primaria de un campo: las demás van por «Claves foráneas». */
const PointTo = ({ tables, value, onChange }) => {
  const key = (t) => `${t.schema}.${t.name}`
  const all = (tables ?? []).filter((t) => pks(t).length === 1)
  return <Select label="Clave foránea: tabla a la que apunta" value={value ? key(value) : ''} disabled={!all.length} onChange={(k) => onChange(all.find((t) => key(t) === k))}
    items={[['', !tables ? 'Buscando tablas…' : all.length ? 'Ninguna' : 'No hay tablas con clave primaria'], ...all.map((t) => [key(t), label(t), { note: `${pks(t)[0].name}, ${pks(t)[0].ty}`, icon: Link2 }])]} />
}

/** La casilla escribe dentro de la misma cadena del tipo: «varchar(100)». */
function LengthInput({ ty, disabled, onChange }) {
  const [focus, setFocus] = useState(false)
  const [type, len] = typeParts(ty), kind = lengthOf(type)
  // Con el foco no se apaga: borrar el 11 de «int(11)» no debe echar de la casilla
  const none = !kind && !len && !focus
  const example = { Longitud: '100', 'Cifras, decimales': '10,2', Valores: "'a','b'", 'Decimales de segundo': '3' }[kind]
  return <input class="len" aria-label="Longitud" value={len} disabled={disabled || none} placeholder={none ? 'No lleva' : example} onInput={(e) => onChange(typeJoin(type, e.currentTarget.value))} onFocus={() => setFocus(true)} onBlur={() => setFocus(false)} spellcheck={false} />
}
const lengthHint = (engine, ty) => {
  const hint = { Longitud: 'Tamaño máximo: en un varchar, cuántas letras caben.', 'Cifras, decimales': 'Cifras en total y decimales: «10,2».', Valores: "Los valores permitidos, entre comillas: 'a','b'.", 'Decimales de segundo': 'Decimales de segundo, de 0 a 6.' }[lengthOf(typeParts(ty)[0])]
  if (engine === 'sqlite') return `${hint ?? 'Este tipo no lleva longitud.'} SQLite guarda la longitud pero no la hace cumplir.`
  return hint ?? 'Este tipo no lleva longitud. Para poner un límite, usa varchar.'
}

function TableDialog({ id, db, schemas, done }) {
  const engine = engineOf(id)
  const [name, setName] = useState('')
  const [schema, setSchema] = useState(engine === 'postgres' ? 'public' : '')
  const [cols, setCols] = useState([{ ...blank(engine), name: 'id', ty: { mysql: 'bigint', postgres: 'bigint', sqlite: 'INTEGER' }[engine], nullable: false, auto: engine !== 'sqlite', pk: true }, blank(engine)])
  const [state, setState] = useState({})
  const [tables, lost] = useTables(id, db)
  const up = (i, p) => setCols(cols.map((c, j) => (j === i ? { ...c, ...p } : c)))
  const used = fkNames(tables), real = cols.filter((c) => c.name.trim())
  const change = { op: 'create_table', table: { db, schema, name: name.trim() }, columns: real.map(plainCol), fks: real.filter((c) => c.to).map((c) => linkOf(c, name.trim(), schema, used)) }
  const [sql, setSql] = useState('')
  const sig = JSON.stringify(change)
  useEffect(() => { let on = true; call('plan', { id, change }).then((s) => on && setSql(s.join(';\n') + ';'), () => on && setSql('')); return () => { on = false } }, [sig])
  const go = async () => {
    setState({ busy: true })
    try { await call('apply', { id, db, change }); dispatchEvent(new CustomEvent('schema-changed', { detail: { id, db } })); done(change.table) } catch (e) { setState({ error: String(e) }) }
  }
  return (
    <Modal help="table" wide title="Nueva tabla" onClose={() => done()} busy={state.busy} onSubmit={go} foot={<><Cancel done={done} busy={state.busy} /><Btn kind="pri" type="submit" busy={state.busy} disabled={!sql}>Crear tabla</Btn></>}>
      <div class="cols">
        <Field label="Nombre"><input value={name} onInput={(e) => setName(e.currentTarget.value)} spellcheck={false} /></Field>
        {engine === 'postgres' && <Field label="Esquema"><Combo value={schema} onChange={setSchema} items={schemas} /></Field>}
      </div>
      <div class="scroll"><table class="plain edit">
        <thead><tr><th>Columna</th><th>Tipo</th><th>Longitud</th><th>Clave foránea</th><th>Por defecto</th><th>Clave</th><th>Nulo</th><th>Auto</th><th /></tr></thead>
        <tbody>{cols.map((c, i) => (
          <tr key={i}>
            <td><input aria-label="Nombre de la columna" value={c.name} onInput={(e) => up(i, { name: e.currentTarget.value })} spellcheck={false} /></td>
            <td><Combo label="Tipo" value={typeParts(c.ty)[0]} disabled={!!c.to} onChange={(ty) => up(i, { ty: retype(c.ty, ty) })} items={TYPES[engine]} /></td>
            <td><LengthInput ty={c.ty} disabled={!!c.to} onChange={(ty) => up(i, { ty })} /></td>
            <td><PointTo tables={tables} value={c.to} onChange={(t) => up(i, point(c, t, cols.filter((x) => x !== c).map((x) => x.name)))} /></td>
            <td><input aria-label="Valor por defecto" value={c.default ?? ''} disabled={c.auto || !!c.to} onInput={(e) => up(i, { default: e.currentTarget.value || null })} placeholder="Sin valor" spellcheck={false} /></td>
            <td><Check aria-label="Clave primaria" checked={c.pk} onChange={(pk) => up(i, { pk, nullable: pk ? false : c.nullable })} /></td>
            <td><Check aria-label="Admite NULL" checked={c.nullable} disabled={c.pk} onChange={(nullable) => up(i, { nullable })} /></td>
            <td><Check aria-label="Autoincremental" checked={c.auto} disabled={!!c.to || (engine === 'sqlite' && !c.pk)} onChange={(auto) => up(i, { auto })} /></td>
            <td><IconBtn icon={Trash2} label="Quitar columna" onClick={() => setCols(cols.filter((_, j) => j !== i))} /></td>
          </tr>
        ))}</tbody>
      </table></div>
      <p class="dim">{engine === 'sqlite' ? 'La longitud va en la casilla «Longitud», por ejemplo en un varchar. SQLite la guarda pero no la hace cumplir.'
        : `La longitud va en la casilla «Longitud»: la llevan varchar y char (letras), decimal (cifras, decimales)${engine === 'mysql' ? ', enum (valores)' : ''} y las horas (decimales de segundo).`}</p>
      <Btn icon={Plus} kind="ghost" onClick={() => setCols([...cols, blank(engine)])}>Añadir columna</Btn>
      {lost && <p class="note err">No se pudieron leer las tablas para las claves foráneas: {lost}</p>}
      {sql && <pre class="code">{sql}</pre>}
      {state.error && <p class="note err" role="alert">{state.error}</p>}
    </Modal>
  )
}

/** `table`: la tabla del campo. Uno nuevo puede nacer ya como clave foránea; vuelve en `fk`. */
function ColumnDialog({ id, table, column, done }) {
  const engine = engineOf(id)
  const [c, setC] = useState(column ?? blank(engine))
  const [tables, lost] = useTables(id, table.db, !!column)
  const others = tables?.find((t) => t.name === table.name && t.schema === table.schema)?.columns.map((x) => x.name) ?? []
  const save = () => {
    const out = { ...plainCol(c), name: c.name.trim(), default: c.default || null }
    if (out.name) done(c.to ? { ...out, fk: linkOf({ ...c, name: out.name }, table.name, table.schema, fkNames(tables)) } : out)
  }
  const up = (k) => (e) => setC({ ...c, [k]: e.currentTarget.value })
  const lock = column?.generated
  return (
    <Modal help="cols" title={column ? `Editar ${column.name}` : 'Nuevo campo'} onClose={() => done()} onSubmit={save}
      foot={<><Cancel done={done} /><Btn kind="pri" type="submit" disabled={!c.name.trim()}>Revisar SQL</Btn></>}>
      <Field label="Nombre"><input value={c.name} onInput={up('name')} spellcheck={false} /></Field>
      <div class="cols">
        <Field label="Tipo"><Combo label="Tipo" value={typeParts(c.ty)[0]} onChange={(ty) => setC({ ...c, ty: retype(c.ty, ty) })} disabled={lock || !!c.to} items={TYPES[engine]} /></Field>
        <Field label="Longitud" hint={lengthHint(engine, c.ty)}><LengthInput ty={c.ty} disabled={lock || !!c.to} onChange={(ty) => setC({ ...c, ty })} /></Field>
      </div>
      {!column && <Field label="Clave foránea" hint={lost ? `No se pudieron leer las tablas: ${lost}` : c.to ? `Guardará ${pks(c.to)[0].name} de ${c.to.name}. No se podrá borrar una fila de ${c.to.name} que esté en uso; puedes cambiar esa regla en «Claves foráneas».` : 'Elige una tabla para que el campo apunte a ella. El nombre y el tipo se ponen solos.'}><PointTo tables={tables} value={c.to} onChange={(t) => setC(point(c, t, others))} /></Field>}
      <Field label="Valor por defecto" hint="Expresión SQL: 'texto', 0, CURRENT_TIMESTAMP"><input value={c.default ?? ''} onInput={up('default')} disabled={lock || c.auto || !!c.to} spellcheck={false} /></Field>
      {engine === 'mysql' && c.on_update && <Field label="ON UPDATE"><input value={c.on_update} onInput={up('on_update')} spellcheck={false} /></Field>}
      {engine !== 'sqlite' && <Field label="Comentario"><input value={c.comment} onInput={up('comment')} disabled={lock} /></Field>}
      <div class="row"><Check checked={c.nullable} onChange={(v) => setC({ ...c, nullable: v })} disabled={lock || c.pk}>Admite NULL</Check>
        {engine !== 'sqlite' && <Check checked={c.auto} onChange={(v) => setC({ ...c, auto: v })} disabled={lock || !!c.to}>Autoincremental</Check>}</div>
      {engine === 'sqlite' && column && !lock && <p class="dim">SQLite no cambia columnas directamente: la tabla se reconstruye con sus datos, índices y triggers.</p>}
      {lock && <p class="dim">Es una columna generada: solo se puede cambiar su nombre.</p>}
    </Modal>
  )
}

/** Columnas en el orden en que se marcan. */
const Pick = ({ all, value, onChange, label: l, show = (n) => n }) => (
  <div class="field" role="group" aria-label={l}><span>{l}</span><div class="picks">{all.map((n) => <Check key={n} checked={value.includes(n)} onChange={(v) => onChange(v ? [...value, n] : value.filter((x) => x !== n))}>{show(n)}{value.length > 1 && value.includes(n) ? <i class="dim"> {value.indexOf(n) + 1}.º</i> : ''}</Check>)}</div></div>
)

/** `old`: índice que se edita. Sus columnas van como están escritas, para conservar prefijo, orden y expresiones. */
function IndexDialog({ table, columns, old, done }) {
  const [cols, setCols] = useState(old?.parts ?? [])
  const [unique, setUnique] = useState(!!old?.unique)
  const [name, setName] = useState(old?.name ?? '')
  const keep = old && [/ USING (?!btree$)\w+$/i.exec(old.head)?.[0], old.tail].filter(Boolean).join(' ').trim()
  const auto = `${unique ? 'uq' : 'idx'}_${table}_${cols.join('_') || 'columna'}`.slice(0, 60)
  return (
    <Modal help="indexes" title={old ? `Editar ${old.name}` : 'Nuevo índice'} onClose={() => done()} onSubmit={() => cols.length && done({ name: name.trim() || auto, columns: cols, unique })} foot={<><Cancel done={done} /><Btn kind="pri" type="submit" disabled={!cols.length}>Revisar SQL</Btn></>}>
      <Pick label="Columnas" all={old ? [...old.parts, ...columns.filter((n) => !old.columns.includes(n))] : columns} value={cols} onChange={setCols} show={(n) => (old?.parts.includes(n) ? unquoted(n) : n)} />
      <Field label="Nombre"><input value={name} placeholder={auto} onInput={(e) => setName(e.currentTarget.value)} spellcheck={false} /></Field>
      <Check checked={unique} onChange={setUnique} disabled={old?.constraint}>No permitir valores repetidos</Check>
      {keep && <p class="dim">Se conserva: <code>{keep}</code></p>}
    </Modal>
  )
}

const bare = (ty) => ty.toLowerCase().replace(/\(\d+\)/, '').replace(/^integer$/, 'int').trim()
const RULES = { RESTRICT: 'Impedirlo en el acto (RESTRICT)', 'SET NULL': 'Dejar el campo en NULL', 'SET DEFAULT': 'Poner el valor por defecto' }
/** Relación de una tabla con otra; el campo puede ser nuevo. `tables` trae columnas y claves de toda la base. `old`: clave que se edita. */
function FkDialog({ id, table, tables, from, to, toCol, old, done }) {
  const engine = engineOf(id)
  const key = (t) => `${t.schema}.${t.name}`
  const me = tables.find((t) => key(t) === key(table))
  const pkOf = (t) => t.columns.find((c) => c.pk)?.name ?? t.columns[0].name
  const goal = old && tables.find((t) => key(t) === `${old.ref_schema || table.schema}.${old.ref_table}`)
  // «cliente_id» o «id_cliente» suelen apuntar a «cliente» o «clientes»
  const stem = from?.toLowerCase().replace(/^id_|_?id$/g, '')
  const like = stem && tables.find((t) => t !== me && [stem, `${stem}s`, `${stem}es`].includes(t.name.toLowerCase()))
  // Con varias columnas, o hacia otra base, solo se cambia la regla
  const fixed = old && (old.columns.length > 1 || !goal?.columns.some((c) => c.name === old.ref_columns[0]))
  const [ref, setRef] = useState(to ?? key((!fixed && goal) || like || (tables.find((t) => t !== me) ?? me)))
  const target = tables.find((t) => key(t) === ref)
  const [rc, setRc] = useState(toCol ?? (old && !fixed ? old.ref_columns[0] : pkOf(target)))
  const guess = (t, c) => `${t.name}_${c}`
  const [col, setCol] = useState(old?.columns[0] ?? from ?? '') // vacío: campo nuevo
  const [name, setName] = useState(null)
  const [rule, setRule] = useState(old?.on_delete ?? 'NO ACTION')
  const go = (k) => { const t = tables.find((x) => key(x) === k); setRef(k); setRc(pkOf(t)) }
  const own = me.columns.find((c) => c.name === col), far = target.columns.find((c) => c.name === rc)
  const fresh = name ?? guess(target, rc)
  const taken = !col && me.columns.some((c) => c.name.toLowerCase() === fresh.trim().toLowerCase())
  const odd = own && engine !== 'sqlite' && bare(own.ty) !== bare(far.ty)
  const submit = () => {
    if (fixed) return done({ ...old, on_delete: rule })
    const c = col || fresh.trim()
    if (!c || taken) return
    done({ name: fkName(fkNames(tables), table.name, c), columns: [c], ref_schema: target.schema === table.schema ? '' : target.schema, ref_table: target.name, ref_columns: [rc], on_delete: rule,
      new_column: col ? null : { ...blank(engine), name: c, ty: far.ty, collation: far.collation } })
  }
  const rules = [['NO ACTION', 'Impedirlo si tiene filas relacionadas'], ['CASCADE', 'Borrar también las filas relacionadas'], ...(!own || own.nullable ? [['SET NULL', RULES['SET NULL']]] : [])]
  if (old && !rules.some(([k]) => k === old.on_delete)) rules.push([old.on_delete, RULES[old.on_delete] ?? old.on_delete])
  return (
    <Modal help="fks" title={old ? `Editar ${old.name}` : `Relacionar ${table.name}`} onClose={() => done()} onSubmit={submit} foot={<><Cancel done={done} /><Btn kind="pri" type="submit" disabled={!fixed && (taken || (!col && !fresh.trim()))}>Revisar SQL</Btn></>}>
      {fixed ? <p class="dim">{old.columns.join(', ')} apunta a {old.ref_table} ({old.ref_columns.join(', ')}). {old.columns.length > 1 ? 'Al tener varias columnas' : 'Al estar en otra base de datos'}, aquí solo se cambia la regla.</p> : <>
      <div class="cols"><Field label="Apunta a la tabla"><Select value={ref} onChange={go} items={tables.map((t) => [key(t), label(t)])} /></Field>
        <Field label="Campo de destino"><Select value={rc} onChange={setRc} items={target.columns.map((c) => [c.name, c.name, { note: c.ty, icon: c.pk ? KeyRound : undefined }])} /></Field></div>
      <Field label={`Campo de ${table.name}`}><Select value={col} onChange={setCol} items={[...(old ? [] : [['', 'Crear un campo nuevo', { icon: Plus }]]), ...me.columns.map((c) => [c.name, c.name, { note: c.ty, icon: c.pk ? KeyRound : undefined }])]} /></Field>
      {!col && <Field label="Nombre del campo nuevo" hint={taken ? 'Ya existe un campo con ese nombre.' : `Será de tipo ${far.ty}, igual que el de destino.`}><input value={fresh} onInput={(e) => setName(e.currentTarget.value)} spellcheck={false} /></Field>}
      {odd && <p class="note err">Los tipos no coinciden: {own.name} es {own.ty} y {rc} es {far.ty}. El servidor puede rechazarlo.</p>}</>}
      <Field label={`Al borrar la fila de ${fixed ? old.ref_table : target.name}`}><Select value={rule} onChange={setRule} items={rules} /></Field>
    </Modal>
  )
}

const TextDialog = ({ title, text, done }) => (
  <Modal wide title={title} onClose={() => done()} onSubmit={() => done()} foot={<><Btn onClick={() => navigator.clipboard.writeText(text)}>Copiar</Btn><Btn kind="pri" type="submit">Cerrar</Btn></>}><pre class="code tall">{text}</pre></Modal>
)

const ALL = { conn: ConnDialog, password: Password, trust: Trust, risk: Risk, confirm: Confirm, prompt: Prompt, filter: FilterBy, sql: SqlReview, export: ExportDialog, format: Format, csv: Csv, value: ValueDialog, table: TableDialog, column: ColumnDialog, index: IndexDialog, fk: FkDialog, sqlfile: SqlFile, text: TextDialog, settings: SettingsDialog, favorite: FavoriteDialog, project: ProjectDialog, auto: AutoDialog, simulate: SimulateDialog, newprogram: NewDialog, runprogram: RunDialog, care: CareDialog, user: UserDialog, newpass: PassDialog, params: Params, duplicate: Duplicate }
export function Dialog({ dialog }) {
  const D = ALL[dialog.type]
  return <D key={dialog.type} {...dialog.props} done={dialog.done} />
}
