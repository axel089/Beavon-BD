import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks'
import { ArrowDown, ArrowUp, CornerDownRight } from 'lucide-preact'
import { S, toast } from './store.js'
import { cells, dateOf, imageOf, isBlob, isNull, isNum, plural, size, textOf } from './values.js'

/** Alto de fila en px: el mismo valor que --row en styles.css. */
const ROW = { compact: 25, normal: 30, wide: 36 }
const GUTTER = 52

function Value({ v }) {
  if (v === undefined) return <span class="null">(auto)</span>
  if (isNull(v)) return <span class="null">NULL</span>
  const img = imageOf(v)
  if (img) return <span class="blob img">Imagen {img.name} <i>{size(v.len)}</i></span>
  if (isBlob(v)) return <span class="blob">{v.len ? `0x${v.b.slice(0, 24)}${v.len > 12 ? '…' : ''}` : 'vacío'} <i>{size(v.len)}</i></span>
  const t = textOf(v)
  return t.length > 300 ? t.slice(0, 300) + '…' : t
}

/**
 * Rejilla virtualizada. `cell(r, c)` da el valor; `onEdit(r, c, texto|null)` recibe cambios.
 * `onPaste(filas, r, c)` recibe lo copiado de una hoja de cálculo. `jump(r, c)` devuelve cómo ir a la fila relacionada, si la hay: { text, run }.
 * `short(r, c)` dice si solo llegó el principio del valor y `full(r, c)` lo pide entero.
 */
export function Grid({ cols, count, cell, full = cell, short, rowState, dirty, sort, onSort, onEdit, onPaste, jump, onOpen, onMenu, onHeadMenu, sel, setSel, active, setActive, offset = 0, empty, name }) {
  const H = ROW[S.prefs.density]
  const box = useRef()
  const [top, setTop] = useState(0)
  const [view, setView] = useState({ h: 400, w: 800 })
  const [edit, setEdit] = useState(null) // { r, c, text }
  const [widths, setWidths] = useState({})
  const [over, setOver] = useState(null) // celda con relación bajo el puntero: solo ella lleva la flecha
  const live = useRef(null) // el blur al desmontar el campo no debe confirmar dos veces
  live.current = edit

  const auto = useMemo(() => {
    const n = Math.min(count, 60)
    return cols.map((c, i) => {
      let m = c.name.length + 3
      for (let r = 0; r < n; r++) {
        const v = c.date ? dateOf(cell(r, i)) : cell(r, i)
        m = Math.max(m, isNull(v) ? 4 : isBlob(v) ? 32 : textOf(v).slice(0, 60).split('\n')[0].length)
      }
      return Math.max(72, Math.min(340, Math.round(m * 7.4 + 26)))
    })
  }, [cols, count > 0])
  const w = cols.map((c, i) => widths[c.name] ?? auto[i])
  const x = w.reduce((a, v) => (a.push(a.at(-1) + v), a), [GUTTER])

  useLayoutEffect(() => {
    const o = new ResizeObserver(() => setView({ h: box.current.clientHeight, w: box.current.clientWidth }))
    o.observe(box.current)
    return () => o.disconnect()
  }, [])

  useEffect(() => {
    if (!active) return
    const b = box.current
    const y = active.r * H
    if (y < b.scrollTop) b.scrollTop = y
    else if (y + H * 2 > b.scrollTop + b.clientHeight) b.scrollTop = y + H * 2 - b.clientHeight
    const l = x[active.c], r = x[active.c + 1]
    if (l - GUTTER < b.scrollLeft) b.scrollLeft = l - GUTTER
    else if (r > b.scrollLeft + b.clientWidth) b.scrollLeft = r - b.clientWidth
  }, [active?.r, active?.c])

  const first = Math.max(0, Math.floor(top / H) - 6)
  const last = Math.min(count, Math.ceil((top + view.h) / H) + 6)

  const start = (r, c, text) => {
    if (!onEdit || rowState?.(r) === 'deleted') return
    const v = cell(r, c)
    if (cols[c].locked) return
    if (text === undefined && (imageOf(v) || textOf(v).startsWith('data:image/') || textOf(v).includes('\n') || short?.(r, c) || (isBlob(v) && v.len * 2 !== v.b.length))) return onOpen?.(r, c)
    live.current = { r, c, text: text ?? textOf(v), touched: text !== undefined }
    setEdit(live.current)
  }
  const commit = (dr = 0, dc = 0) => {
    if (!live.current) return
    const { r, c, text, touched } = live.current
    live.current = null
    setEdit(null)
    // Salir de una celda NULL sin escribir no la convierte en texto vacío
    if (touched || text !== textOf(cell(r, c))) onEdit(r, c, text)
    go(r + dr, c + dc)
    box.current.focus({ preventScroll: true })
  }
  const go = (r, c, extend) => {
    if (!count) return
    r = Math.max(0, Math.min(count - 1, r))
    c = Math.max(0, Math.min(cols.length - 1, c))
    setActive({ r, c })
    if (extend) setSel(range(sel.from ?? active?.r ?? r, r))
    else setSel({ from: r, rows: new Set() })
  }
  const range = (a, b) => {
    const rows = new Set()
    for (let i = Math.min(a, b); i <= Math.max(a, b); i++) rows.add(i)
    return { from: a, rows }
  }

  const copy = async () => {
    const rows = [...sel.rows].sort((a, b) => a - b)
    const long = rows.reduce((n, r) => n + cols.filter((_, c) => short?.(r, c)).length, 0)
    const get = long > 20 ? cell : full // muchos valores largos serían muchas idas al servidor
    try {
      const out = [cols.map((c) => c.name).join('\t')]
      for (const r of rows) {
        const l = []
        for (let c = 0; c < cols.length; c++) l.push(textOf(await get(r, c)).replace(/[\t\n\r]+/g, ' '))
        out.push(l.join('\t'))
      }
      await navigator.clipboard.writeText(rows.length ? out.join('\n') : textOf(await full(active.r, active.c)))
      if (long > 20) toast(`Copiado, pero solo con el principio de ${plural(long, 'valor largo', 'valores largos')}. Para tenerlos enteros, exporta la tabla.`)
    } catch (e) { toast(e, 'error') }
  }

  const key = (e) => {
    if (e.target !== box.current) return
    // Teclas que llegan antes de que el campo tenga el foco
    if (live.current) {
      if (e.key.length === 1 && !e.ctrlKey && !e.metaKey) { live.current = { ...live.current, text: live.current.text + e.key }; setEdit(live.current); e.preventDefault() }
      else if (e.key === 'Enter' || e.key === 'Tab') { commit(e.key === 'Enter' ? 1 : 0, e.key === 'Tab' ? 1 : 0); e.preventDefault() }
      return
    }
    const a = active ?? { r: 0, c: 0 }
    const page = Math.floor(view.h / H) - 2
    const mod = e.ctrlKey || e.metaKey
    const moves = { ArrowUp: [-1, 0], ArrowDown: [1, 0], ArrowLeft: [0, -1], ArrowRight: [0, 1], PageUp: [-page, 0], PageDown: [page, 0] }
    if (moves[e.key]) go(a.r + moves[e.key][0], a.c + moves[e.key][1], e.shiftKey)
    else if (e.key === 'Home') go(mod ? 0 : a.r, 0)
    else if (e.key === 'End') go(mod ? count - 1 : a.r, cols.length - 1)
    else if (!active) return
    else if (e.key === 'Enter' && e.shiftKey) onOpen?.(a.r, a.c)
    else if (e.key === 'Enter' || e.key === 'F2') start(a.r, a.c)
    else if (mod && e.key.toLowerCase() === 'c') copy()
    else if (mod && e.key.toLowerCase() === 'a') setSel(range(0, count - 1))
    else if (mod && e.shiftKey && e.key.toLowerCase() === 'n' && !cols[a.c].locked) onEdit?.(a.r, a.c, null)
    // Los datos guardados solo se editan con doble clic, Intro o F2; en una fila nueva se escribe directamente
    else if (onEdit && rowState?.(a.r) === 'added' && e.key.length === 1 && !mod && !e.altKey) start(a.r, a.c, e.key)
    else return
    e.preventDefault()
  }

  const resize = (e, i) => {
    e.preventDefault()
    e.stopPropagation()
    const x0 = e.clientX, w0 = w[i]
    const move = (m) => setWidths((s) => ({ ...s, [cols[i].name]: Math.max(48, w0 + m.clientX - x0) }))
    const up = () => (removeEventListener('pointermove', move), removeEventListener('pointerup', up))
    addEventListener('pointermove', move)
    addEventListener('pointerup', up)
  }

  const rows = []
  for (let r = first; r < last; r++) {
    const st = rowState?.(r)
    rows.push(
      <div key={r} role="row" aria-rowindex={r + 2} aria-selected={sel.rows.has(r)} class={`tr ${st ?? ''} ${sel.rows.has(r) ? 'picked' : ''} ${active?.r === r ? 'cur' : ''}`} style={{ transform: `translateY(${r * H}px)` }}>
        <div role="rowheader" class="gut" onPointerDown={(e) => {
          if (e.button) return
          setActive({ r, c: active?.c ?? 0 })
          if (e.shiftKey) setSel(range(sel.from ?? r, r))
          else if (e.ctrlKey) { const n = new Set(sel.rows); n.has(r) ? n.delete(r) : n.add(r); setSel({ from: r, rows: n }) }
          else setSel(range(r, r))
        }} onContextMenu={(e) => onMenu?.(e, r, active?.c ?? 0)}>{offset + r + 1}</div>
        {cols.map((c, i) => {
          const v = cell(r, i)
          const on = active?.r === r && active.c === i
          const ed = edit?.r === r && edit.c === i
          const to = !ed && jump?.(r, i)
          return (
            <div key={i} id={on ? `${name}-on` : undefined} role="gridcell" class={`td ${c.num || isNum(v) ? 'num' : ''} ${on ? 'on' : ''} ${dirty?.(r, i) ? 'dirty' : ''} ${to ? 'link' : ''}`} style={{ width: `${w[i]}px` }}
              onPointerDown={(e) => { if (!e.button && !ed) e.ctrlKey && to ? to.run() : go(r, i, e.shiftKey) }}
              onPointerEnter={to && (() => setOver(`${r}:${i}`))}
              onDblClick={() => (onEdit ? start(r, i) : onOpen?.(r, i))}
              onContextMenu={(e) => { setActive({ r, c: i }); onMenu?.(e, r, i) }}>
              {ed ? (
                <input ref={(n) => n && document.activeElement !== n && (n.focus(), edit.touched ? n.setSelectionRange(n.value.length, n.value.length) : n.select())} value={edit.text} aria-label={c.name} spellcheck={false}
                  onInput={(e) => setEdit({ ...edit, text: e.currentTarget.value, touched: true })}
                  onBlur={() => commit()}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') commit(1)
                    else if (e.key === 'Tab') commit(0, e.shiftKey ? -1 : 1)
                    else if (e.key === 'Escape') { live.current = null; setEdit(null); box.current.focus({ preventScroll: true }) }
                    else return
                    e.preventDefault()
                    e.stopPropagation()
                  }} />
              ) : <Value v={cols[i].date ? dateOf(v) : v} />}
              {to && (on || over === `${r}:${i}`) && <button type="button" class="jump" tabIndex={-1} aria-label={to.text} title={`${to.text} (Ctrl + clic)`} onPointerDown={(e) => e.stopPropagation()} onDblClick={(e) => e.stopPropagation()} onClick={to.run}><CornerDownRight size={13} strokeWidth={2} /></button>}
            </div>
          )
        })}
      </div>,
    )
  }

  return (
    <div class="grid" id={name} ref={box} tabIndex={0} role="grid" aria-label={name} aria-rowcount={count + 1} aria-colcount={cols.length} aria-activedescendant={active ? `${name}-on` : undefined}
      onScroll={(e) => setTop(e.currentTarget.scrollTop)} onKeyDown={key}
      onPaste={(e) => { const t = e.clipboardData.getData('text/plain'); if (e.target.tagName === 'INPUT' || !onPaste || !t) return; e.preventDefault(); onPaste(cells(t), active?.r ?? 0, active?.c ?? 0) }}>
      <div class="thead" role="row" style={{ width: `${x.at(-1)}px` }}>
        <div class="gut" />
        {cols.map((c, i) => (
          <div key={c.name + i} role="columnheader" class={`th ${c.num ? 'num' : ''}`} style={{ width: `${w[i]}px` }} title={`${c.name} · ${c.ty}`} aria-sort={sort?.col === c.name ? (sort.desc ? 'descending' : 'ascending') : undefined} onContextMenu={(e) => onHeadMenu?.(e, i)}>
            {onSort ? (
              <button tabIndex={-1} onClick={() => onSort(c.name)}>
                <span>{c.name}</span>
                {sort?.col === c.name && (sort.desc ? <ArrowDown size={13} /> : <ArrowUp size={13} />)}
              </button>
            ) : <span class="tname">{c.name}</span>}
            <i class="rz" onPointerDown={(e) => resize(e, i)} onDblClick={() => setWidths(({ [c.name]: _, ...s }) => s)} />
          </div>
        ))}
      </div>
      <div class="tbody" style={{ height: `${count * H}px`, width: `${x.at(-1)}px` }}>{rows}</div>
      {!count && <div class="none">{empty}</div>}
    </div>
  )
}
