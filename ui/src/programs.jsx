import { useEffect, useRef, useState } from 'preact/hooks'
import { CalendarClock, CircleAlert, Copy, Eye, Pencil, Play, Plus, Save, ScrollText, SquareFunction, Trash2, Undo2, Zap } from 'lucide-preact'
import { S, ask, call, change, closeTab, conn, label, locked, openMenu, openTab, patchTab, pending, set, toast, uid } from './store.js'
import { usePack } from './windows.js'
import { Editor } from './editor.jsx'
import { Row, writes } from './sidebar.jsx'
import { Btn, Check, Field, Help, IconBtn, Modal, Select, useKey } from './ui.jsx'

/* Vistas, procedimientos, funciones, triggers y eventos: los datos los da program.rs. */

const PLURAL = { procedure: 'Procedimientos', function: 'Funciones', trigger: 'Triggers', event: 'Eventos' }
export const KIND = { view: 'Vista', materialized: 'Vista', procedure: 'Procedimiento', function: 'Función', trigger: 'Trigger', event: 'Evento' }
export const PICON = { view: Eye, materialized: Eye, procedure: ScrollText, function: SquareFunction, trigger: Zap, event: CalendarClock }
const THE = { view: 'la vista', materialized: 'la vista', procedure: 'el procedimiento', function: 'la función', trigger: 'el trigger', event: 'el evento' }

/** Lo que se puede crear en ese motor. Los procedimientos de PostgreSQL llegaron con la versión 11. */
const kinds = (id) => {
  const e = conn(id).engine
  if (e === 'sqlite') return ['view', 'trigger']
  if (e === 'mysql') return ['view', 'procedure', 'function', 'trigger', 'event']
  return ['view', parseInt(/\d+/.exec(S.open[id]?.version ?? '')) >= 11 && 'procedure', 'function', 'trigger'].filter(Boolean)
}
export const createMenu = (id, db) => kinds(id).map((k) => writes(id, { icon: PICON[k], text: `${KIND[k]}…`, run: () => newProgram(id, db, k) }))

const runs = (p) => p.kind === 'procedure' || p.kind === 'function'
export const openProgram = (id, db, p) => openTab({ kind: 'program', conn: id, db, schema: p.schema, name: p.name, ident: p.ident, table: p.table, ptype: p.kind, program: p })
export const editView = (id, db, o) => openProgram(id, db, { kind: o.note === 'materializada' ? 'materialized' : 'view', schema: o.schema, name: o.name, table: '', ident: '', note: '' })

export async function dropProgram(id, db, p) {
  if (!(await change(id, db, { op: 'drop_program', db, program: p }, { title: `Eliminar ${THE[p.kind]} ${p.name}`, action: 'Eliminar', danger: true }))) return
  S.tabs.filter((t) => t.kind === 'program' && t.conn === id && t.db === db && t.ptype === p.kind && t.name === p.name && t.schema === p.schema && t.ident === p.ident && t.table === p.table).forEach((t) => { pending.delete(t.id); closeTab(t.id) })
}

export const programMenu = (id, db, p) => [
  { icon: Pencil, text: locked(id) ? 'Ver código' : 'Editar código', run: () => openProgram(id, db, p) },
  runs(p) && { icon: Play, text: 'Ejecutar…', run: async () => {
    try { const c = await call('program_code', { id, db, program: p }); c.runs ? runProgram(id, db, p, c.params) : toast('Es la función de un trigger: se ejecuta sola cuando cambian las filas.') } catch (e) { toast(e, 'error') }
  } },
  { icon: Copy, text: 'Copiar nombre', run: () => navigator.clipboard.writeText(p.name) },
  '-',
  writes(id, { icon: Trash2, text: 'Eliminar…', danger: true, run: () => dropProgram(id, db, p) }),
].filter(Boolean)

const last = new Map() // valores con los que se ejecutó cada uno por última vez
/** Pide los valores y ejecuta en una consulta, que se reutiliza la próxima vez. */
export async function runProgram(id, db, p, params) {
  const key = [id, db, p.kind, p.schema, p.name, p.ident].join('|')
  let values = params.map(() => null)
  if (params.some((x) => x.mode !== 'out')) {
    values = await ask('runprogram', { program: p, params, last: last.get(key) })
    if (!values) return
    last.set(key, values)
  }
  const sql = await call('program_call', { engine: conn(id).engine, program: p, params, values })
  const t = S.tabs.find((x) => x.runs === key)
  if (t) { patchTab(t.id, { auto: sql }); set({ active: t.id }) }
  else openTab({ kind: 'sql', conn: id, db, sql: '', auto: sql, runs: key, title: `Ejecutar ${p.name}` })
}

export function RunDialog({ program: p, params, last: was, done }) {
  const [v, setV] = useState(was ?? params.map((x) => (x.optional ? '' : null)))
  const [none, setNone] = useState(params.map((x, i) => (was ? was[i] === null : false)))
  const up = (i, x) => setV(v.map((y, j) => (j === i ? x : y)))
  return (
    <Modal title={`Ejecutar ${p.name}`} onClose={() => done()} onSubmit={() => done(params.map((x, i) => (x.mode === 'out' || none[i] ? null : v[i] ?? '')))}
      foot={<><Btn onClick={() => done()}>Cancelar</Btn><Btn icon={Play} kind="pri" type="submit">Ejecutar</Btn></>}>
      {params.map((x, i) => x.mode !== 'out' && (
        <div class="pfield" key={i}><Field label={<>{x.name || `Parámetro ${i + 1}`} <small>{x.ty}</small></>}><input value={none[i] ? '' : v[i] ?? ''} disabled={none[i]} placeholder={none[i] ? 'NULL' : x.optional ? 'Vacío: usa su valor por defecto' : ''} spellcheck={false} onInput={(e) => up(i, e.currentTarget.value)} /></Field>
          <Check checked={none[i]} onChange={(n) => setNone(none.map((y, j) => (j === i ? n : y)))}>NULL</Check></div>
      ))}
    </Modal>
  )
}

/** Texto de partida: funciona tal cual y enseña dónde va cada cosa. */
function template(engine, k, n, o) {
  const q = (s) => (/^[a-z_][a-z0-9_]*$/.test(s) ? s : engine === 'mysql' ? `\`${s.replaceAll('`', '``')}\`` : `"${s.replaceAll('"', '""')}"`)
  const name = q(n), pg = engine === 'postgres'
  const t = o.table ? (o.table.schema && o.table.schema !== 'public' ? `${q(o.table.schema)}.` : '') + q(o.table.name) : 'tabla'
  if (k === 'view') return `CREATE VIEW ${name} AS\nSELECT *\nFROM ${t};`
  if (k === 'procedure') return pg ? `CREATE PROCEDURE ${name}(valor integer)\nLANGUAGE plpgsql\nAS $$\nBEGIN\n  -- Escribe aquí lo que debe hacer\n  RAISE NOTICE 'Recibido: %', valor;\nEND;\n$$;` : `CREATE PROCEDURE ${name}(IN valor INT)\nBEGIN\n  -- Escribe aquí lo que debe hacer\n  SELECT valor;\nEND`
  if (k === 'function') return pg ? `CREATE FUNCTION ${name}(valor integer)\nRETURNS integer\nLANGUAGE plpgsql\nAS $$\nBEGIN\n  -- Escribe aquí el cálculo\n  RETURN valor * 2;\nEND;\n$$;` : `CREATE FUNCTION ${name}(valor INT)\nRETURNS INT\nDETERMINISTIC\nBEGIN\n  -- Escribe aquí el cálculo\n  RETURN valor * 2;\nEND`
  if (k === 'event') return `CREATE EVENT ${name}\nON SCHEDULE EVERY ${o.every} ${o.unit}\nDO\nBEGIN\n  -- Escribe aquí lo que debe hacer cada vez\nEND`
  const row = o.act === 'DELETE' ? 'OLD' : 'NEW'
  const head = `CREATE TRIGGER ${name}\n${o.when} ${o.act} ON ${t}\nFOR EACH ROW`
  if (pg) return `CREATE FUNCTION ${q(`${n}_fn`)}()\nRETURNS trigger\nLANGUAGE plpgsql\nAS $$\nBEGIN\n  -- ${row} es la fila; por ejemplo: ${row}.campo\n  RETURN ${row};\nEND;\n$$;\n\n${head}\nEXECUTE FUNCTION ${q(`${n}_fn`)}();`
  return engine === 'mysql' ? `${head}\nBEGIN\n  -- ${row} es la fila; por ejemplo: ${row}.campo\nEND` : `${head}\nBEGIN\n  -- ${row} es la fila; por ejemplo: ${row}.campo\n  SELECT 1;\nEND;`
}

export async function newProgram(id, db, k) {
  if (locked(id)) return toast(`${locked(id)} y no admite cambios.`)
  const tables = (S.open[id].objects[db] ?? []).filter((o) => !o.view || k === 'view')
  if (k === 'trigger' && !tables.length) return toast('Crea primero una tabla: un trigger siempre va unido a una.')
  const r = await ask('newprogram', { kind: k, tables })
  if (r) openTab({ kind: 'program', conn: id, db, schema: '', name: r.name, ptype: k, fresh: uid(), sql: template(conn(id).engine, k, r.name, r) })
}

const UNITS = [['MINUTE', 'minutos'], ['HOUR', 'horas'], ['DAY', 'días'], ['WEEK', 'semanas'], ['MONTH', 'meses']]
export function NewDialog({ kind: k, tables, done }) {
  const [name, setName] = useState('')
  const [o, setO] = useState({ at: 0, when: 'AFTER', act: 'INSERT', every: 1, unit: 'DAY' })
  const f = k === 'view' || k === 'function'
  const up = (p) => setO({ ...o, ...p })
  return (
    <Modal help={k} title={`${f ? 'Nueva' : 'Nuevo'} ${KIND[k].toLowerCase()}`} onClose={() => done()} onSubmit={() => name.trim() && done({ ...o, every: Math.max(1, parseInt(o.every) || 1), name: name.trim(), table: tables[o.at] })}
      foot={<><Btn onClick={() => done()}>Cancelar</Btn><Btn kind="pri" type="submit" disabled={!name.trim()}>Escribir código</Btn></>}>
      <Field label="Nombre"><input value={name} spellcheck={false} onInput={(e) => setName(e.currentTarget.value)} /></Field>
      {(k === 'trigger' || k === 'view') && tables.length > 0 && <Field label={k === 'view' ? 'Muestra datos de' : 'Vigila la tabla'}><Select value={o.at} onChange={(at) => up({ at })} items={tables.map((t, i) => [i, label(t)])} /></Field>}
      {k === 'trigger' && <div class="cols">
        <Field label="Se ejecuta"><Select value={o.when} onChange={(when) => up({ when })} items={[['BEFORE', 'Antes de guardar el cambio'], ['AFTER', 'Después de guardar el cambio']]} /></Field>
        <Field label="Cuando se"><Select value={o.act} onChange={(act) => up({ act })} items={[['INSERT', 'añade una fila'], ['UPDATE', 'cambia una fila'], ['DELETE', 'borra una fila']]} /></Field></div>}
      {k === 'event' && <div class="cols"><Field label="Se repite cada"><input type="number" min="1" value={o.every} onInput={(e) => up({ every: e.currentTarget.value })} /></Field><Field label="Unidad"><Select value={o.unit} onChange={(unit) => up({ unit })} items={UNITS} /></Field></div>}
      <p class="dim">Se abre con un ejemplo que puedes cambiar. No se crea nada hasta que lo guardes.</p>
    </Modal>
  )
}

export function ProgramTab({ tab, on }) {
  const { conn: id, db, program: p } = tab
  const c = conn(id)
  const api = useRef()
  const was = tab.was?.program // llega de otra ventana
  const [code, setCode] = useState(was?.code ?? (p ? null : { sql: tab.sql, params: [], runs: false }))
  const [sql, setSql] = useState(was?.sql ?? tab.sql ?? '')
  const [error, setError] = useState(null)
  const [busy, setBusy] = useState(false)
  const k = tab.ptype
  const load = async (q = p) => {
    try { const r = await call('program_code', { id, db, program: q }); setCode(r); setSql(r.sql); api.current?.set(r.sql); setError(null); return r } catch (e) { setError(String(e)) }
  }
  useEffect(() => { if (p && !was?.code) load() }, [])
  usePack(tab, 'program', () => !busy && { code, sql })
  useEffect(() => { if (on) api.current?.focus() }, [on, !code])
  const dirty = !!code && sql !== code.sql
  pending.set(tab.id, dirty ? 1 : 0)
  useEffect(() => set({}), [dirty])

  const save = async () => {
    if (busy || S.dialog || (!dirty && p) || locked(id)) return
    if (c.env === 'prod' && !(await ask('confirm', { id, title: `Guardar ${tab.name}`, text: `Se va a ${p ? 'cambiar' : 'crear'} ${THE[k]} en ${c.name}.`, action: 'Guardar' }))) return
    setBusy(true)
    setError(null)
    try {
      const r = await call('program_save', { id, db, old: p ?? null, sql })
      const q = r.program
      patchTab(tab.id, { program: q, name: q.name, schema: q.schema, ident: q.ident, table: q.table, ptype: q.kind, fresh: undefined })
      toast(r.note || `Guardado: ${KIND[q.kind].toLowerCase()} «${q.name}».`)
      const l = await load(q)
      dispatchEvent(new CustomEvent('schema-changed', { detail: { id, db } }))
      return l && { q, l }
    } catch (e) { setError(String(e)) } finally { setBusy(false) }
  }
  const run = async () => {
    if (!dirty && p) return runProgram(id, db, p, code.params)
    const r = await save()
    if (r?.l.runs) runProgram(id, db, r.q, r.l.params)
  }
  useKey((e) => {
    if (!on || S.dialog || S.palette || !(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== 's') return
    e.preventDefault()
    save()
  })
  const can = !locked(id)
  const may = code && (p ? code.runs : k === 'procedure' || k === 'function')
  const where = [KIND[k], tab.table && `de ${tab.table}`, !p && 'sin crear todavía'].filter(Boolean).join(' ')
  if (!code) return error ? <div class="fail"><h2>No se pudo abrir {tab.name}</h2><p>{error}</p><Btn onClick={() => load()}>Reintentar</Btn></div> : <div class="tabbody"><div class="skel big"><i /><i /><i /></div></div>
  return (
    <div class="tabbody">
      <div class="bar">
        <span class="dim">{where}</span><Help id={k === 'materialized' ? 'view' : k} /><span class="grow" />
        {p && can && <IconBtn icon={Trash2} label={`Eliminar ${THE[k]}`} onClick={() => dropProgram(id, db, p)} />}
        {p && dirty && <Btn icon={Undo2} kind="ghost" onClick={() => { api.current.set(code.sql); setError(null) }}>Descartar</Btn>}
        {may && (can || !dirty) && <Btn icon={Play} disabled={busy} onClick={run}>{dirty || !p ? 'Guardar y ejecutar' : 'Ejecutar'}</Btn>}
        {can && <Btn icon={Save} kind="pri" busy={busy} disabled={p && !dirty} title="Guardar (Ctrl + S)" onClick={save}>{p ? 'Guardar' : 'Crear'}</Btn>}
      </div>
      {error && <p class="note err flat perr" role="alert"><CircleAlert size={16} strokeWidth={1.75} /><span>{error}</span></p>}
      <div class="pcode"><Editor api={api} engine={c.engine} conn={id} db={db} value={sql} onRun={may ? run : undefined} onChange={setSql} fixed={!can} label={`Código de ${tab.name}`} /></div>
    </div>
  )
}

/** Grupos plegados bajo las tablas de una base. Solo aparecen los que tienen algo. */
export function Programs({ id, db, depth }) {
  const [open, setOpen] = useState({})
  const list = S.open[id].programs?.[db]
  if (typeof list === 'string') return <p class={`hint d${depth}`} title={list}>No se pudieron leer las rutinas</p>
  const cur = S.tabs.find((t) => t.id === S.active)
  return Object.keys(PLURAL).map((k) => {
    const mine = (list ?? []).filter((p) => p.kind === k)
    const I = PICON[k]
    if (!mine.length) return null
    return (
      <div key={k}>
        <Row depth={depth} group icon={<I size={15} strokeWidth={1.75} />} text={PLURAL[k]} tag={<small>{mine.length}</small>} open={!!open[k]} onClick={() => setOpen({ ...open, [k]: !open[k] })}
          menu={() => [writes(id, { icon: Plus, text: `${KIND[k]}…`, run: () => newProgram(id, db, k) })]} />
        {open[k] && <div class="kids"><div>{mine.map((p) => (
          <Row key={`${p.schema}.${p.name}.${p.table}.${p.ident}`} depth={depth + 1} icon={<I size={15} strokeWidth={1.75} />} text={label(p)}
            tip={[label(p), p.table && `en ${p.table}`, p.note].filter(Boolean).join(' · ')}
            active={cur?.kind === 'program' && cur.conn === id && cur.db === db && cur.ptype === k && cur.name === p.name && cur.schema === p.schema && cur.ident === p.ident && cur.table === p.table}
            onClick={() => openProgram(id, db, p)} menu={() => programMenu(id, db, p)} />
        ))}</div></div>}
      </div>
    )
  })
}

/** La misma lista en la ficha de la base. */
export function ProgramList({ id, db, q }) {
  const list = S.open[id]?.programs?.[db]
  if (!Array.isArray(list)) return null
  const hits = list.filter((p) => label(p).toLowerCase().includes(q.toLowerCase()))
  if (!hits.length) return null
  return (
    <><h2 class="sub">Rutinas, triggers y eventos</h2>
      <table class="plain rows">
        <thead><tr><th>Nombre</th><th>Clase</th><th>Detalle</th><th /></tr></thead>
        <tbody>{hits.map((p) => { const I = PICON[p.kind]; return (
          <tr key={`${p.kind}${p.schema}.${p.name}.${p.table}.${p.ident}`} onClick={() => openProgram(id, db, p)} onContextMenu={(e) => openMenu(e, programMenu(id, db, p))}>
            <td><I size={15} strokeWidth={1.75} /><button type="button" class="link">{label(p)}</button></td>
            <td>{KIND[p.kind]}</td><td class="dim">{[p.table && `en ${p.table}`, p.note].filter(Boolean).join(', ')}</td>
            <td class="ops">{runs(p) && <IconBtn icon={Play} label={`Ejecutar ${p.name}`} onClick={(e) => { e.stopPropagation(); programMenu(id, db, p)[1].run() }} />}</td>
          </tr>
        ) })}</tbody>
      </table></>
  )
}
