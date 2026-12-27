/* Icono de la barra superior con el avance de las exportaciones, y su panel */
import './jobs.css'
import { useEffect, useRef, useState } from 'preact/hooks'
import { X } from 'lucide-preact'
import { alive, forget, joint, pct, saw, shown, stopJob } from './jobs.js'
import { Btn, IconBtn, Pop, useKey } from './ui.jsx'
import { plural } from './values.js'

const MARK = { run: 'M10 13V7M7.6 9.4 10 7l2.4 2.4', ok: 'm7 10.3 2.1 2.1L13.2 8', error: 'M10 6.4v4.2M10 13.4v.1', stop: 'M8.2 8.2h3.6v3.6H8.2z' }
/** El dibujo del centro dice el estado; el anillo, cuánto falta. A trazos si no se conoce el total. */
const Ring = ({ state, part, mark = state }) => (
  <svg class={`ring ${state} ${part === null ? 'wait' : ''}`} width="20" height="20" viewBox="0 0 20 20" aria-hidden="true">
    <circle cx="10" cy="10" r="8.5" /><circle key={part === null} class="arc" cx="10" cy="10" r="8.5" pathLength="100" stroke-dasharray={part === null ? '7 5.5' : `${part * 100} 100`} /><path class={mark} d={MARK[mark]} />
  </svg>
)

function Job({ j, onGone, onOpen }) {
  const s = j.step, run = j.state === 'run'
  return (
    <li>
      <div class="jh"><Ring state={j.state} part={run ? s.part ?? null : 1} /><b>{j.title}</b>
        {run ? <Btn aria-label={`Detener ${j.title}`} disabled={j.stopping} onClick={() => stopJob(j)}>{j.stopping ? 'Deteniendo…' : 'Detener'}</Btn> : <IconBtn icon={X} size={14} label={`Quitar ${j.title} de la lista`} onClick={onGone} />}</div>
      <p class="dim">{j.from} → {j.to}</p>
      {run ? <>
        {s.part != null && <div class="tf-bar" role="progressbar" aria-label={`Avance de ${j.title}`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct(s.part)}><i style={{ transform: `scaleX(${s.part})` }} /></div>}
        <p class="jn"><span>{s.text || 'Preparando'}</span><span>{[s.total > 1 && `tabla ${Math.min(s.done + 1, s.total)} de ${s.total}`, s.rows > 0 && plural(s.rows, 'fila', 'filas'), s.part != null && `${pct(s.part)} %`].filter(Boolean).join(', ')}</span></p>
      </> : <>
        <p class={`note ${{ ok: 'ok', error: 'err' }[j.state] ?? ''}`}>{j.state === 'ok' ? `Terminada: ${j.text}.` : j.text}</p>
        {j.notes?.length > 0 && <ul class="tf-notes">{j.notes.map((n, i) => <li key={i}>{n}</li>)}</ul>}
        {j.open && <div><Btn onClick={onOpen}>Abrir el destino</Btn></div>}
      </>}
    </li>
  )
}

export function JobsButton() {
  const [, tick] = useState(0)
  const [open, setOpen] = useState(false) // 'over': se cierra al apartarse; 'pin': se queda
  const box = useRef(), btn = useRef(), timer = useRef(), since = useRef(0), back = useRef(false)
  useEffect(() => {
    const f = () => tick((n) => n + 1)
    addEventListener('jobs', f)
    return () => removeEventListener('jobs', f)
  }, [])
  const later = (f, ms) => { clearTimeout(timer.current); timer.current = setTimeout(f, ms) }
  const show = (how) => { clearTimeout(timer.current); if (!open) since.current = Date.now(); setOpen(how) }
  const hide = () => {
    clearTimeout(timer.current)
    setOpen(false)
    if (Date.now() - since.current > 600) saw() // pasar de largo con el ratón no es verlo
  }
  useKey((e) => {
    if (e.key !== 'Escape' || !open) return
    e.preventDefault()
    back.current = true // que devolver el foco no lo vuelva a abrir
    // En el cuerpo se queda el foco si el botón que lo tenía ya no está
    if (document.activeElement === document.body || box.current.contains(document.activeElement)) btn.current.focus()
    back.current = false
    hide()
  }, [open])
  if (!alive()) return null
  const l = shown(), run = l.filter((j) => j.state === 'run').length
  const bad = l.some((j) => j.state === 'error' && !j.seen), ok = l.some((j) => j.state === 'ok' && !j.seen)
  const ended = bad ? 'error' : ok ? 'ok' : 'stop'
  return (
    <div class="jobsbox" ref={box}
      onPointerEnter={(e) => e.pointerType === 'mouse' && (open ? clearTimeout(timer.current) : later(() => show('over'), 120))}
      onPointerLeave={() => (open === 'over' ? later(hide, 250) : clearTimeout(timer.current))}
      onFocusIn={(e) => !open && !back.current && e.target.matches(':focus-visible') && show('over')}
      onFocusOut={(e) => open && e.relatedTarget && !box.current.contains(e.relatedTarget) && hide()}>
      <button type="button" class="ib" ref={btn} aria-haspopup="dialog" aria-expanded={!!open} aria-label={`Exportaciones: ${run ? `${run} en curso${bad ? ', alguna con error' : ''}` : { error: 'terminadas con errores', ok: 'terminadas', stop: 'detenidas' }[ended]}`}
        onClick={(e) => {
          if (open === 'pin') return hide()
          show('pin')
          if (!e.detail) setTimeout(() => box.current?.querySelector('.jobs button')?.focus())
        }}>
        <Ring state={run ? 'run' : ended} part={run ? joint() : 1} mark={bad ? 'error' : undefined} />
      </button>
      {open && <Pop anchor={btn} onClose={hide} role="dialog" aria-label="Exportaciones"><ul class="jobs">{[...l].reverse().map((j) => <Job key={j.id} j={j} onGone={() => { forget(j); if (!alive()) setOpen(false) }} onOpen={() => { hide(); j.open() }} />)}</ul></Pop>}
    </div>
  )
}
