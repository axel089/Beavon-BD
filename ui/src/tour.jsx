import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks'
import { Table2, X } from 'lucide-preact'
import { S, set } from './store.js'
import { Btn, IconBtn } from './ui.jsx'
import { TOURS, find } from './tour.js'
import './tour.css'

/** Un recorrido en marcha: oscurece la pantalla menos la parte de la que habla. */
export function Tour({ id }) {
  const ref = useRef(), card = useRef(), hole = useRef()
  const steps = useRef(null)
  steps.current ??= TOURS[id].steps.filter(([at, , , x]) => !x?.opt || find(at))
  const all = steps.current
  const [n, setN] = useState(0)
  const [at, title, text, x] = all[n]
  const close = () => set({ tour: null })
  const go = (d) => (n + d >= all.length ? close() : setN(Math.max(0, n + d)))

  useLayoutEffect(() => { const d = ref.current; d.showModal(); return () => d.close() }, [])
  useLayoutEffect(() => {
    if (x?.click) find(x.click)?.click()
    const place = () => {
      const el = find(at), c = card.current, h = hole.current
      ref.current.classList.toggle('mid', !el)
      if (!el) return
      let r = el.getBoundingClientRect()
      if (r.bottom > innerHeight || r.top < 0) { el.scrollIntoView({ block: 'nearest' }); r = el.getBoundingClientRect() }
      const l = Math.max(4, r.left - 5), t = Math.max(4, r.top - 5), R = Math.min(innerWidth - 4, r.right + 5), b = Math.min(innerHeight - 4, r.bottom + 5)
      Object.assign(h.style, { left: `${l}px`, top: `${t}px`, width: `${R - l}px`, height: `${b - t}px` })
      const w = c.offsetWidth, H = c.offsetHeight, G = 12, fit = (v, max) => Math.max(G, Math.min(v, max - G))
      const [cx, cy] = b + G + H < innerHeight - G ? [l, b + G] : t - G - H > G ? [l, t - G - H] : R + G + w < innerWidth - G ? [R + G, t] : l - G - w > G ? [l - G - w, t] : [R - w - G, b - H - G]
      Object.assign(c.style, { left: `${fit(cx, innerWidth - w)}px`, top: `${fit(cy, innerHeight - H)}px` })
    }
    place()
    // Lo que se abre con el paso, o termina de cargar, puede moverlo de sitio
    const every = setInterval(place, 200)
    addEventListener('resize', place)
    return () => { clearInterval(every); removeEventListener('resize', place) }
  }, [n])
  useEffect(() => { card.current.querySelector('.btn.pri').focus() }, [n])
  const key = (e) => {
    e.stopPropagation() // los atajos de la aplicación esperan
    if (e.key === 'ArrowRight') go(1)
    else if (e.key === 'ArrowLeft') go(-1)
    else if ((e.ctrlKey || e.metaKey) || /^F\d/.test(e.key)) e.preventDefault()
  }
  return (
    <dialog class="tour" ref={ref} aria-label={`Recorrido: ${TOURS[id].name}`} onCancel={(e) => { e.preventDefault(); close() }} onKeyDown={key}>
      <i class="hole" ref={hole} />
      <div class="tour-card" ref={card}>
        <header><small>{TOURS[id].name}</small><IconBtn icon={X} size={14} label="Cerrar el recorrido" onClick={close} /></header>
        <div aria-live="polite"><h2>{title}</h2><p>{text}</p>
          {/* Solo cuando la parte de la que habla aún no está en pantalla */}
          {x?.code && <pre class="code tour-eg">{x.code}</pre>}
          {x?.rows && <ul class="tour-eg" aria-label="Ejemplo">{x.rows.map(([name, k, tag]) => <li key={name}><Table2 size={15} strokeWidth={1.75} /><b>{name}</b><span class={`tag ${k}`}>{tag}</span></li>)}</ul>}</div>
        <footer><span class="dim">{n + 1} de {all.length}</span><span class="grow" />{n > 0 && <Btn onClick={() => go(-1)}>Atrás</Btn>}<Btn kind="pri" onClick={() => go(1)}>{n + 1 < all.length ? 'Siguiente' : 'Terminar'}</Btn></footer>
      </div>
    </dialog>
  )
}
