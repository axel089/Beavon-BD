import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks'
import { CircleQuestionMark, Check as Tick, ChevronDown, ChevronRight, CircleAlert, Footprints, Search, X } from 'lucide-preact'
import { HELP, showTour, tourOf } from './help.js'
import { S, dismiss, set } from './store.js'
import { plural } from './values.js'

export const calm = () => document.documentElement.dataset.motion === 'off' || matchMedia('(prefers-reduced-motion: reduce)').matches

/** Deja en su sitio una copia inerte que se desvanece; así quien quita `el` no espera a la animación. */
export function leave(el) {
  const r = el?.getBoundingClientRect()
  if (!r?.width || calm()) return
  const g = document.createElement('div')
  const copy = el.cloneNode(true)
  g.className = `${el.className} leaving`
  g.inert = true
  g.popover = 'manual' // capa superior: también se ve sobre un diálogo
  g.append(...copy.childNodes)
  g.style.cssText = `left:${r.left}px;top:${r.top}px;width:${r.width}px;height:${r.height}px`
  document.body.append(g)
  g.showPopover()
  const now = g.querySelectorAll('*')
  el.querySelectorAll('*').forEach((n, i) => { if (n.scrollTop) now[i].scrollTop = n.scrollTop })
  now.forEach((n) => n.removeAttribute('id'))
  g.scrollTop = el.scrollTop
  setTimeout(() => g.remove(), 130)
}

/** Un icono puede ser un componente (Lucide) o un elemento ya creado. */
const Icon = ({ i: I, size = 15 }) => (typeof I === 'function' ? <I size={size} strokeWidth={1.75} /> : I)

export const IconBtn = ({ icon: I, label, size = 16, ...p }) => (
  <button type="button" class="ib" title={label} aria-label={label} {...p}><I size={size} strokeWidth={1.75} /></button>
)

export function Btn({ icon: I, kind = '', busy, children, ...p }) {
  return (
    <button type="button" class={`btn ${kind}`} {...p} disabled={p.disabled || busy} aria-busy={busy || undefined}>
      {busy ? <span class="spin" /> : I && <I size={15} strokeWidth={1.75} />}
      {children}
    </button>
  )
}

export function Segmented({ value, onChange, items, label }) {
  const box = useRef(), pill = useRef()
  const fit = () => {
    const b = box.current?.querySelector('[aria-checked=true]'), p = pill.current
    if (!p) return
    if (!b?.offsetWidth) return p.classList.remove('live')
    p.style.transform = `translateX(${b.offsetLeft}px)`
    p.style.width = `${b.offsetWidth}px`
    // La primera colocación no se anima
    if (!p.classList.contains('live')) { p.offsetWidth; p.classList.add('live') }
  }
  useLayoutEffect(fit, [value, items.length])
  useEffect(() => {
    const o = new ResizeObserver(fit)
    o.observe(box.current)
    return () => o.disconnect()
  }, [])
  const known = items.some(([v]) => v === value)
  const key = (e) => {
    const d = { ArrowLeft: -1, ArrowUp: -1, ArrowRight: 1, ArrowDown: 1 }[e.key]
    if (!d) return
    e.preventDefault()
    const n = (items.findIndex(([v]) => v === value) + d + items.length) % items.length
    onChange(items[n][0])
    box.current.querySelectorAll('button')[n].focus()
  }
  return (
    <div class="seg" role="radiogroup" aria-label={label} ref={box} onKeyDown={key}>
      <i class="pill" ref={pill} hidden={!known} />
      {items.map(([v, t], i) => (
        <button type="button" key={v} role="radio" aria-checked={value === v} tabIndex={value === v || (!known && !i) ? 0 : -1} onClick={() => onChange(v)}>{t}</button>
      ))}
    </div>
  )
}

/** Pulsar la etiqueta de una lista la enfoca, como en Windows. Sin esto, el clic que la cierra desde la etiqueta la volvía a abrir. */
const labelClick = (e) => {
  const s = e.currentTarget.querySelector('.sel, .combo input')
  if (s && !e.target.closest('button, input, .combo, .pop')) { e.preventDefault(); s.focus() }
}
export const Field = ({ label, hint, children, class: c = '' }) => (
  <label class={`field ${c}`} onClick={labelClick}><span>{label}</span>{children}{hint && <small>{hint}</small>}</label>
)
export const Check = ({ checked, onChange, children, ...p }) => (
  <label class="check"><input type="checkbox" checked={checked} onChange={(e) => onChange(e.currentTarget.checked)} {...p} />{children !== undefined && <span>{children}</span>}</label>
)

/** Ajuste de encendido y apagado inmediato; para elegir elementos de una lista, Check. */
export const Switch = ({ checked, onChange, label, ...p }) => (
  <button type="button" role="switch" class="switch" aria-checked={!!checked} aria-label={label} onClick={() => onChange(!checked)} {...p} />
)

/** Fila de ajuste: título, descripción y control a la derecha. */
export const Row = ({ title, note, children }) => (
  <div class="setting"><div><b>{title}</b>{note && <p>{note}</p>}</div>{children}</div>
)

/** Panel flotante pegado a `anchor`. Va en la capa superior: ni un diálogo ni un panel con desplazamiento lo recortan. */
export function Pop({ anchor, onClose, children, ...p }) {
  const ref = useRef()
  const close = useRef()
  close.current = onClose
  useLayoutEffect(() => {
    const el = ref.current, a = anchor.current.getBoundingClientRect()
    el.style.minWidth = `${a.width}px`
    el.showPopover()
    const h = el.offsetHeight, w = el.offsetWidth, under = innerHeight - a.bottom - 10, over = a.top - 10
    const up = h > under && over > under
    el.style.maxHeight = `${Math.min(340, up ? over : under)}px`
    el.style.left = `${Math.max(6, Math.min(a.left, innerWidth - w - 6))}px`
    el.style.top = up ? 'auto' : `${a.bottom + 4}px`
    el.style.bottom = up ? `${innerHeight - a.top + 4}px` : 'auto'
    el.classList.toggle('up', up)
    const away = (e) => { if (!el.contains(e.target) && !anchor.current?.contains(e.target)) close.current() }
    const moved = (e) => { if (e.target !== el && !el.contains(e.target)) close.current() }
    const size = () => close.current()
    document.addEventListener('pointerdown', away, true)
    document.addEventListener('scroll', moved, true)
    addEventListener('resize', size)
    return () => {
      document.removeEventListener('pointerdown', away, true)
      document.removeEventListener('scroll', moved, true)
      removeEventListener('resize', size)
      leave(el)
    }
  }, [])
  // Dentro de una etiqueta, el clic volvería a activar el control que abre la lista
  return <div class="menu pop" popover="manual" ref={ref} onClick={(e) => e.preventDefault()} {...p}>{children}</div>
}

/** Botón «?» que explica una función; los textos están en help.js. */
export function Help({ id }) {
  const [open, setOpen] = useState(false)
  const anchor = useRef()
  const [, title, text, steps] = HELP[id]
  const close = () => setOpen(false)
  // Un diálogo encima taparía la pantalla de la que habla; el de exportar tiene el suyo
  const tour = tourOf(id) && (id === 'export' || !anchor.current?.closest('dialog'))
  return (
    <span class="help" ref={anchor}>
      <button type="button" class="ib q" aria-label={`Ayuda: ${title}`} title={open ? undefined : `¿Qué es? ${title}`} aria-expanded={open} onClick={(e) => { e.stopPropagation(); setOpen(!open) }}
        onBlur={close} onKeyDown={(e) => { if (open && e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close() } }}><CircleQuestionMark size={16} strokeWidth={1.75} /></button>
      {open && <Pop anchor={anchor} onClose={close} role="status" onPointerDown={(e) => e.preventDefault()}><Topic {...{ title, text, steps }} tour={tour && (() => { close(); showTour(id, tourOf(id) === 'home') })} /></Pop>}
    </span>
  )
}
export const Topic = ({ title, text, steps, tour }) => <div class="topic">{title && <b>{title}</b>}{text.map((t) => <p key={t}>{t}</p>)}{steps && <ol>{steps.map((t) => <li key={t}>{t}</li>)}</ol>}{tour && <Btn icon={Footprints} onClick={tour}>Ver recorrido</Btn>}</div>

let seq = 0
function useUid() {
  const r = useRef(null)
  return (r.current ??= `ls${++seq}`)
}

function Options({ id, items, at, setAt, onPick, value }) {
  useLayoutEffect(() => { document.getElementById(`${id}-${at}`)?.scrollIntoView({ block: 'nearest' }) }, [at])
  return items.map(([v, t, o], n) => (
    <div key={v} id={`${id}-${n}`} role="option" class={`opt ${n === at ? 'at' : ''}`} aria-selected={value !== undefined && String(v) === String(value ?? '')} aria-disabled={o?.disabled || undefined}
      onPointerDown={(e) => e.preventDefault()} onPointerMove={() => n !== at && setAt(n)} onClick={() => !o?.disabled && onPick(v)}>
      {o?.icon && <Icon i={o.icon} />}<span>{t}</span>{o?.note && <small class={o.code ? 'code-note' : undefined}>{o.note}</small>}<Tick size={15} class="tick" />
    </div>
  ))
}

/** Siguiente opción activa en la dirección `d`, sin pasar por las desactivadas. */
const step = (items, from, d) => {
  for (let i = from + d; i >= 0 && i < items.length; i += d) if (!items[i][2]?.disabled) return i
  return from
}
const plain = (s) => String(s).toLowerCase().normalize('NFD').replace(/\p{M}/gu, '')

function Choices({ anchor, id, items, value, label, onPick, onClose }) {
  const [q, setQ] = useState('')
  const find = items.length > 8
  const hits = q ? items.filter(([, t, o]) => plain(`${t} ${o?.note ?? ''}`).includes(plain(q))) : items
  const [at, setAt] = useState(() => { const i = items.findIndex(([v]) => String(v) === String(value ?? '')); return i < 0 ? step(items, -1, 1) : i })
  const focus = useRef()
  const typed = useRef({ s: '', t: 0 })
  useLayoutEffect(() => { focus.current.focus({ preventScroll: true }) }, [])
  // Al pasar a otra ventana también se cierra
  useLayoutEffect(() => { const f = () => onClose(); addEventListener('blur', f); return () => removeEventListener('blur', f) }, [])
  const key = (e) => {
    e.stopPropagation()
    if (e.key === 'Tab') return onClose(true) // el foco vuelve al control y Tab sigue desde ahí
    if (e.key === 'ArrowDown') setAt(step(hits, at, 1))
    else if (e.key === 'ArrowUp') setAt(step(hits, at, -1))
    else if (e.key === 'PageDown') setAt(step(hits, Math.min(hits.length - 1, at + 8) - 1, 1))
    else if (e.key === 'PageUp') setAt(step(hits, Math.max(0, at - 8) + 1, -1))
    else if (e.key === 'Home' && !find) setAt(step(hits, -1, 1))
    else if (e.key === 'End' && !find) setAt(step(hits, hits.length, -1))
    else if (e.key === 'Enter' || (e.key === ' ' && !find)) { if (hits[at] && !hits[at][2]?.disabled) onPick(hits[at][0]) }
    else if (e.key === 'Escape') onClose(true)
    else if (!find && e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
      const t = typed.current
      t.s = Date.now() - t.t > 700 ? e.key : t.s + e.key
      t.t = Date.now()
      const i = hits.findIndex(([, x, o]) => !o?.disabled && plain(x).startsWith(plain(t.s)))
      if (i >= 0) setAt(i)
    } else return
    e.preventDefault()
  }
  const live = { 'aria-activedescendant': hits[at] ? `${id}-${at}` : undefined }
  return (
    <Pop anchor={anchor} onClose={() => onClose()} onKeyDown={key}>
      {find && <div class="find"><Search size={14} strokeWidth={1.75} /><input ref={focus} type="text" value={q} role="combobox" aria-expanded="true" aria-controls={id} aria-label={`Buscar en ${label ?? 'la lista'}`} placeholder="Buscar" spellcheck={false} {...live} onInput={(e) => { setQ(e.currentTarget.value); setAt(0) }} /></div>}
      <div class="opts" role="listbox" id={id} aria-label={label} tabIndex={-1} ref={find ? undefined : focus} {...(find ? {} : live)}>
        <Options {...{ id, at, setAt, onPick, value }} items={hits} />
        {!hits.length && <p class="hint">Nada coincide con «{q}».</p>}
      </div>
    </Pop>
  )
}

/** Lista desplegable. items: [valor, texto, { icon, note, code, disabled }?]. Con `code` la nota es SQL y se ve también en el control cerrado. onChange recibe el valor. */
export function Select({ value, onChange, items, label, placeholder, class: c = '', ...p }) {
  const [open, setOpen] = useState(false)
  const btn = useRef()
  const id = useUid()
  const cur = items.find(([v]) => String(v) === String(value ?? ''))
  const close = (back) => { setOpen(false); if (back) btn.current?.focus({ preventScroll: true }) }
  return (
    <>
      <button type="button" class={`sel ${c}`} ref={btn} role="combobox" aria-haspopup="listbox" aria-expanded={open} aria-controls={open ? id : undefined} aria-label={label} {...p}
        onClick={() => setOpen(!open)} onKeyDown={(e) => { if (/^(ArrowDown|ArrowUp|Enter| )$/.test(e.key) && !e.ctrlKey) { e.preventDefault(); setOpen(true) } }}>
        {cur?.[2]?.icon && <Icon i={cur[2].icon} />}<span class={cur ? '' : 'dim'}>{cur?.[1] ?? placeholder ?? ''}</span>{cur?.[2]?.code && <small class="code-note">{cur[2].note}</small>}<ChevronDown size={15} class="caret" />
      </button>
      {open && <Choices anchor={btn} {...{ id, items, value, label }} onClose={close} onPick={(v) => { close(true); if (String(v) !== String(value ?? '')) onChange(v) }} />}
    </>
  )
}

/** Campo de texto libre con sugerencias. items: textos. onChange recibe el texto. */
export function Combo({ value, onChange, items, label, ...p }) {
  const [open, setOpen] = useState(false)
  const [typed, setTyped] = useState(false)
  const [at, setAt] = useState(-1)
  const box = useRef()
  const id = useUid()
  const hits = (typed ? items.filter((t) => plain(t).includes(plain(value))) : items).map((t) => [t, t])
  const show = open && hits.length > 0
  const begin = (all) => { setTyped(!all); setAt(-1); setOpen(true) }
  const pick = (v) => { onChange(v); setOpen(false) }
  const key = (e) => {
    if (e.key === 'ArrowDown') show ? setAt(step(hits, at, 1)) : begin(true)
    else if (e.key === 'ArrowUp' && show) setAt(step(hits, at, -1))
    else if (e.key === 'Enter' && show && hits[at]) pick(hits[at][0])
    else if (e.key === 'Escape' && show) setOpen(false)
    else return
    e.preventDefault()
    e.stopPropagation()
  }
  return (
    <span class="combo" ref={box}>
      <input value={value} role="combobox" aria-autocomplete="list" aria-expanded={show} aria-controls={show ? id : undefined} aria-activedescendant={show && at >= 0 ? `${id}-${at}` : undefined} aria-label={label} spellcheck={false} {...p}
        onClick={() => !open && begin(true)} onInput={(e) => { onChange(e.currentTarget.value); begin(false) }} onKeyDown={key} onBlur={() => setOpen(false)} />
      <ChevronDown size={15} class="caret" />
      {show && <Pop anchor={box} onClose={() => setOpen(false)}><div class="opts" role="listbox" id={id} aria-label={label}><Options {...{ id, at, setAt, value }} items={hits} onPick={pick} /></div></Pop>}
    </span>
  )
}

export function Modal({ title, help, onClose, wide, class: c = '', children, foot, onSubmit, busy }) {
  const ref = useRef()
  useLayoutEffect(() => {
    const d = ref.current
    d.showModal()
    ;(d.querySelector('[data-focus]') ?? d.querySelector('.body input:not([type=checkbox]), .body textarea, .body .sel, .foot button'))?.focus()
    return () => { leave(d); d.close() }
  }, [])
  // Sin formulario no hay nada que perder: también se cierra pulsando fuera
  return (
    <dialog ref={ref} class={`modal ${wide ? 'wide' : ''} ${c}`} aria-label={title} onCancel={(e) => { e.preventDefault(); if (!busy) onClose() }} onPointerDown={(e) => { if (e.target === ref.current && !onSubmit && !busy) onClose() }}>
      <form onSubmit={(e) => { e.preventDefault(); if (!busy) onSubmit?.() }}>
        <header><h2>{title}</h2>{help && <Help id={help} />}<IconBtn icon={X} label="Cerrar" onClick={() => !busy && onClose()} /></header>
        <div class="body">{children}</div>
        {foot && <div class="foot">{foot}</div>}
      </form>
    </dialog>
  )
}

/** items: '-' o { icon, text, hint, note, danger, disabled, check, run } y, para un submenú, { items }. */
function MenuList({ items, at, close, back, byKey }) {
  const ref = useRef()
  const [sub, setSub] = useState(null) // { i, at, byKey }
  const wait = useRef()
  useLayoutEffect(() => {
    const el = ref.current
    if (at.min) el.style.minWidth = `${at.min}px`
    const w = el.offsetWidth, h = el.offsetHeight
    const flip = at.y + h > innerHeight - 6 && at.up !== undefined && at.up - h > 6
    el.style.left = `${Math.max(6, at.x + w > innerWidth - 6 ? (at.left !== undefined && at.left - w > 6 ? at.left - w : innerWidth - w - 6) : at.x)}px`
    el.style.top = `${flip ? at.up - h : Math.max(6, Math.min(at.y, innerHeight - h - 6))}px`
    el.classList.toggle('up', flip)
    ;(byKey ? el.querySelector('button:not(:disabled)') : el)?.focus({ preventScroll: true })
    return () => { clearTimeout(wait.current); leave(el) }
  }, [])
  const unfold = (i, el, k) => {
    const r = el.getBoundingClientRect()
    setSub({ i, byKey: k, at: { x: r.right + 3, left: r.left - 3, y: r.top - 6 } })
  }
  const key = (e) => {
    const b = [...ref.current.querySelectorAll('button:not(:disabled)')]
    const i = b.indexOf(document.activeElement)
    const fold = i >= 0 && b[i].getAttribute('aria-haspopup')
    if (e.key === 'ArrowDown') b[(i + 1) % b.length]?.focus()
    else if (e.key === 'ArrowUp') b[i < 1 ? b.length - 1 : i - 1]?.focus()
    else if (e.key === 'Home') b[0]?.focus()
    else if (e.key === 'End') b.at(-1)?.focus()
    else if (e.key === 'ArrowRight' && fold) unfold(+b[i].dataset.i, b[i], true)
    else if (e.key === 'ArrowLeft' && back) back()
    else if (e.key === 'Escape' && back) back()
    else if (e.key === 'Escape' || e.key === 'Tab') close()
    else if (e.key.length === 1 && e.key !== ' ' && !e.ctrlKey && !e.metaKey) [...b.slice(i + 1), ...b.slice(0, i + 1)].find((x) => plain(x.textContent).startsWith(plain(e.key)))?.focus()
    else return
    e.preventDefault()
    e.stopPropagation()
  }
  const icons = items.some((m) => m.icon)
  return (
    <>
      <div class="menu" role="menu" tabIndex={-1} ref={ref} onKeyDown={key} onPointerDown={(e) => e.stopPropagation()} onContextMenu={(e) => { e.preventDefault(); e.stopPropagation() }} onPointerLeave={() => !sub && ref.current?.focus({ preventScroll: true })}>
        {items.map((m, i) => m === '-' ? <hr key={i} /> : (
          <button type="button" key={i} data-i={i} role={m.check === undefined ? 'menuitem' : 'menuitemradio'} aria-checked={m.check} aria-haspopup={m.items ? 'menu' : undefined} aria-expanded={m.items ? sub?.i === i : undefined} class={m.danger ? 'danger' : ''} disabled={m.disabled}
            onPointerEnter={(e) => {
              const el = e.currentTarget
              el.focus({ preventScroll: true })
              clearTimeout(wait.current)
              if (sub?.i !== i) wait.current = setTimeout(() => (m.items ? unfold(i, el) : setSub(null)), 120)
            }}
            onClick={(e) => { if (m.items) return unfold(i, e.currentTarget, !e.detail); close(); m.run() }}>
            {m.icon ? <Icon i={m.icon} size={16} /> : icons && <span class="gap" />}<span>{m.text}</span>
            {m.note && <small>{m.note}</small>}{m.hint && <kbd>{m.hint}</kbd>}{m.items && <ChevronRight size={15} class="more" />}{m.check && <Tick size={15} class="tick" />}
          </button>
        ))}
      </div>
      {sub && <MenuList key={sub.i} items={items[sub.i].items} at={sub.at} byKey={sub.byKey} close={close} back={() => { setSub(null); ref.current.querySelector(`[data-i="${sub.i}"]`).focus() }} />}
    </>
  )
}

export function Menu({ menu }) {
  const close = () => { set({ menu: null }); menu.from?.focus?.({ preventScroll: true }) }
  return (
    <div class="veil" onPointerDown={close} onContextMenu={(e) => { e.preventDefault(); close() }}>
      <MenuList key={menu} items={menu.items} at={menu} byKey={menu.byKey} close={close} />
    </div>
  )
}

function Toast({ t }) {
  const ref = useRef()
  const [hold, setHold] = useState(false)
  // Con el puntero encima no se va: da tiempo a leer un error largo
  useEffect(() => {
    if (hold || t.stop) return
    const x = setTimeout(() => dismiss(t.id), t.kind === 'error' ? 9000 : t.act ? 12000 : 4000)
    return () => clearTimeout(x)
  }, [hold])
  useLayoutEffect(() => () => leave(ref.current), [])
  return (
    <div class={`toast ${t.kind}`} ref={ref} role={t.kind === 'error' ? 'alert' : 'status'} onPointerEnter={() => setHold(true)} onPointerLeave={() => setHold(false)}>
      {t.kind === 'error' && <CircleAlert size={16} strokeWidth={1.75} />}<p>{t.text}{t.rows ? ` ${plural(t.rows, 'fila', 'filas')}` : ''}</p>{t.act && <Btn onClick={() => { dismiss(t.id); t.act[1]() }}>{t.act[0]}</Btn>}{t.stop ? <Btn kind="ghost" onClick={t.stop}>Detener</Btn> : <IconBtn icon={X} size={14} label="Cerrar aviso" onClick={() => dismiss(t.id)} />}
    </div>
  )
}

export function Toasts() {
  const ref = useRef()
  useLayoutEffect(() => {
    const el = ref.current, up = el.matches(':popover-open')
    // Un diálogo abierto después lo taparía: se vuelve a subir a lo alto
    if (up && (!S.toasts.length || S.dialog)) el.hidePopover()
    if (S.toasts.length && !el.matches(':popover-open')) el.showPopover()
  }, [S.toasts.length])
  return <div class="toasts" popover="manual" ref={ref}>{S.toasts.map((t) => <Toast key={t.id} t={t} />)}</div>
}

/** Sustituye los globos nativos de `title` en toda la aplicación. El atajo entre paréntesis se muestra aparte. */
export function Tips() {
  const ref = useRef()
  const [tip, setTip] = useState(null) // { el, text }
  useEffect(() => {
    let timer, el
    const hide = () => { clearTimeout(timer); el = null; setTip(null) }
    const show = (t, ms) => {
      const n = t.closest?.('[title], [data-tip]')
      if (n === el) return
      hide()
      if (!n) return
      if (n.title) { n.dataset.tip = n.title; n.removeAttribute('title') }
      el = n
      timer = setTimeout(() => {
        const text = n.title || n.dataset.tip
        // Repetir un texto que ya se lee entero no aporta nada
        const cut = [n, ...n.children].some((x) => x.scrollWidth > x.clientWidth + 1)
        if (n.isConnected && (cut || text !== n.innerText.trim())) setTip({ el: n, text })
      }, ms)
    }
    const over = (e) => show(e.target, 450)
    const focus = (e) => e.target.matches(':focus-visible') && show(e.target, 450)
    document.addEventListener('pointerover', over)
    document.addEventListener('focusin', focus)
    for (const x of ['pointerdown', 'keydown', 'focusout']) document.addEventListener(x, hide, true)
    document.addEventListener('scroll', hide, true)
    return () => {
      hide()
      document.removeEventListener('pointerover', over)
      document.removeEventListener('focusin', focus)
      for (const x of ['pointerdown', 'keydown', 'focusout', 'scroll']) document.removeEventListener(x, hide, true)
    }
  }, [])
  useLayoutEffect(() => {
    if (!tip) return
    const el = ref.current, a = tip.el.getBoundingClientRect()
    el.showPopover()
    const under = a.bottom + 6 + el.offsetHeight < innerHeight
    el.style.left = `${Math.max(6, Math.min(a.left + Math.min(a.width, innerWidth) / 2 - el.offsetWidth / 2, innerWidth - el.offsetWidth - 6))}px`
    el.style.top = `${under ? a.bottom + 6 : a.top - el.offsetHeight - 6}px`
  }, [tip])
  if (!tip) return null
  const [, text, keys] = /^(.*?)(?: \(((?:Ctrl|Mayús|F\d)[^)]*)\))?$/s.exec(tip.text) ?? [, tip.text]
  return <div class="tip" popover="manual" ref={ref} role="tooltip" key={tip.text}>{text}{keys && <kbd>{keys}</kbd>}</div>
}

/** Asa para cambiar el tamaño de un panel. `axis` x: ancho, y: alto; `sign` -1 si el panel crece hacia el principio. */
export function Resizer({ axis = 'x', value, min, max, sign = 1, onChange, onReset, label }) {
  const fit = (n) => Math.round(Math.max(min, Math.min(typeof max === 'function' ? max() : max, n)))
  return (
    <div class={`resizer ${axis}`} role="separator" tabIndex={0} aria-label={label} aria-orientation={axis === 'x' ? 'vertical' : 'horizontal'} aria-valuenow={value} onDblClick={onReset}
      onPointerDown={(e) => {
        if (e.button) return
        e.preventDefault()
        const el = e.currentTarget, from = axis === 'x' ? e.clientX : e.clientY
        el.setPointerCapture(e.pointerId)
        el.classList.add('on')
        el.onpointermove = (m) => onChange(fit(value + ((axis === 'x' ? m.clientX : m.clientY) - from) * sign))
        el.onpointerup = el.onpointercancel = () => { el.onpointermove = null; el.classList.remove('on') }
      }}
      onKeyDown={(e) => {
        const d = { ArrowLeft: -16, ArrowUp: -16, ArrowRight: 16, ArrowDown: 16 }[e.key]
        if (!d || (axis === 'x') !== /Left|Right/.test(e.key)) return
        e.preventDefault()
        onChange(fit(value + d * sign))
      }} />
  )
}

export function useKey(fn, deps) {
  useEffect(() => {
    addEventListener('keydown', fn)
    return () => removeEventListener('keydown', fn)
  }, deps)
}
