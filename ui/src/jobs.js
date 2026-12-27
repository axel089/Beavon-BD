/* Exportaciones y copias en segundo plano: Rust lleva el avance; aquí queda qué es cada una y cómo acabó. */
import { ask, call, toast, uid } from './store.js'

/** { id, kind, title, from, to, conns, state: 'run' | 'ok' | 'error' | 'stop', stopping, step, text, notes, open, old, seen, gone, end } */
export const jobs = []
const told = () => dispatchEvent(new Event('jobs')) // solo repinta el icono, no toda la aplicación
const running = () => jobs.filter((j) => j.state === 'run')
export const pct = (part) => Math.floor(part * 100)

let watching = false
async function watch() {
  if (watching) return
  watching = true
  while (running().length) {
    for (const s of await call('jobs').catch(() => [])) { const j = jobs.find((x) => x.id === s.id); if (j) j.step = s }
    told()
    await new Promise((r) => setTimeout(r, 300))
  }
  watching = false
}

/** Empieza un trabajo y vuelve enseguida. `run(id)` recibe el nombre con el que Rust lo conoce; `ok(r)` devuelve { text, notes, open }. */
export function background({ run, ok, ...about }) {
  if (!running().length) for (const j of jobs) j.old = true // el anillo empieza otra cuenta
  const j = { id: uid(), ...about, state: 'run', step: {} }
  jobs.push(j)
  j.end = (async () => {
    try {
      Object.assign(j, ok(await run(j.id)), { state: 'ok' })
      toast(`${j.kind} terminada: ${j.title}, ${j.text}.`)
    } catch (e) {
      Object.assign(j, j.stopping ? { state: 'stop', text: j.kind === 'Copia' ? String(e) : 'Se detuvo y no se guardó el archivo.' } : { state: 'error', text: String(e) })
      j.stopping ? toast(`${j.title}: ${j.text}`) : toast(`${j.kind} de ${j.title}: ${j.text}`, 'error')
    }
    told()
  })()
  told()
  watch()
}

export function stopJob(j) {
  if (j.stopping || j.state !== 'run') return
  j.stopping = true
  told()
  call('job_stop', { job: j.id }).catch((e) => toast(e, 'error'))
}

export const shown = () => jobs.filter((j) => !j.gone)
export const alive = () => jobs.some((j) => j.state === 'run' || !j.seen)
const tidy = () => { if (!alive()) jobs.length = 0; told() }
/** Lo terminado ya se vio: cuando no quede nada en marcha, el icono desaparece. Un error o un aviso, como dónde quedó la copia de seguridad, se queda hasta quitarlo. */
export const saw = () => { for (const j of jobs) if (j.state === 'stop' || (j.state === 'ok' && !j.notes?.length)) j.seen = true; tidy() }
export const forget = (j) => { j.gone = j.seen = true; tidy() }

/** Avance conjunto de 0 a 1, o null si no se sabe nada. Los acabados siguen contando, para no retroceder. */
export function joint() {
  const l = jobs.filter((j) => !j.old)
  if (l.every((j) => j.state === 'run' && j.step.part == null)) return null
  return l.reduce((n, j) => n + (j.state === 'run' ? j.step.part ?? 0 : 1), 0) / l.length
}

/** Antes de desconectar `id`, o de cerrar la aplicación: pregunta y detiene lo que siga en marcha. */
export async function confirmJobs(id) {
  const busy = () => running().filter((j) => !id || j.conns.includes(id))
  const n = busy().length
  if (!n) return true
  const ok = await ask('confirm', {
    title: n === 1 ? 'Hay una exportación en curso' : `Hay ${n} exportaciones en curso`,
    text: 'Si continúas, se detienen: los archivos a medias se descartan y lo copiado a otra base de datos se deshace.',
    action: 'Detener y continuar',
    danger: true,
  })
  if (!ok) return false
  const l = busy()
  l.forEach(stopJob)
  // shortcut: espera 30 s como mucho a que se deshagan; subirlo si alguna copia tarda más en deshacerse
  await Promise.race([Promise.all(l.map((j) => j.end)), new Promise((r) => setTimeout(r, 30000))])
  return true
}
