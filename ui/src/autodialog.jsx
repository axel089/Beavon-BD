import { useState } from 'preact/hooks'
import { ask, call, change, conn, toast } from './store.js'
import { Btn, Field, Modal } from './ui.jsx'

/** Autoincremental de MySQL, SQLite o identidad de PostgreSQL; o un serial, que es un valor por defecto con su secuencia. */
export const isAuto = (c) => c.auto || /^nextval\(/.test(c.default ?? '')

/** `now`: { next, max, limit } como texto; con números de JavaScript se redondearían los grandes. */
export function AutoDialog({ engine, column, now, done }) {
  const max = BigInt(now.max ?? 0)
  const [v, setV] = useState(String(max < 0n ? 1n : max + 1n))
  const n = /^\d{1,20}$/.test(v.trim()) ? BigInt(v.trim()) : 0n
  const ok = n >= 1n && n <= BigInt(now.limit)
  const low = ok && now.max !== null && n <= max
  return (
    <Modal help="auto" title={`Reiniciar ${column}`} onClose={() => done()} onSubmit={() => ok && done(String(n))} foot={<><Btn onClick={() => done()}>Cancelar</Btn><Btn kind="pri" type="submit" disabled={!ok}>Revisar SQL</Btn></>}>
      <p>{now.max === null ? 'La tabla está vacía' : <>El mayor valor guardado es <b>{now.max}</b></>} y la próxima fila recibiría el <b>{now.next}</b>. Las filas que ya existen no cambian.</p>
      <Field label="Siguiente valor" hint={ok ? undefined : `Escribe un número entero entre 1 y ${now.limit}.`}><input inputmode="numeric" value={v} aria-invalid={!ok} onInput={(e) => setV(e.currentTarget.value)} spellcheck={false} /></Field>
      {low && <p class="note err" role="alert">{engine === 'postgres'
        ? `Ya hay valores hasta el ${now.max}: se repetirán claves y, si la columna no admite repetidos, esas filas nuevas fallarán.`
        : `Ya hay valores hasta el ${now.max}: para no repetir claves, el servidor no baja de ahí y seguirá por el ${max + 1n}.`}</p>}
    </Modal>
  )
}

/** Pide el siguiente valor y lo cambia tras enseñar el SQL. Sin `column`, busca la de la tabla. */
export async function resetAuto(id, table, column) {
  let now
  try {
    column ??= (await call('table_info', { id, table })).columns.find(isAuto)?.name
    if (!column) return toast(`«${table.name}» no tiene ninguna columna autoincremental.`)
    now = await call('auto_state', { id, table, column })
  } catch (e) { return toast(e, 'error') }
  const next = await ask('auto', { engine: conn(id).engine, column, now })
  if (next) await change(id, table.db, { op: 'reset_auto', table, column, next }, { title: `Reiniciar ${table.name}.${column}`, action: 'Reiniciar' })
}
