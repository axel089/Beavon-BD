/* Varias ventanas: pestañas que pasan de una a otra, lo que se guarda de cada una y avisos entre ellas. */
import { listen } from '@tauri-apps/api/event'
import { getAllWebviewWindows, getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow'
import { useEffect, useRef } from 'preact/hooks'
import { ME, S, applyTheme, call, conn, connect, expand, loadConns, park, pending, set, toast, unloaded } from './store.js'
import { loadProjects } from './projects.jsx'
import { wrap, unwrap } from './values.js'

const packs = new Map() // `pestaña|parte` -> función que da su estado, o null si está a medias de algo
/** Una parte de una pestaña dice qué hay que llevarse si cambia de ventana. Al llegar lo encuentra en `tab.was[part]`. */
export function usePack(tab, part, f) {
  const now = useRef()
  now.current = f
  useEffect(() => {
    const k = `${tab.id}|${part}`
    packs.set(k, () => now.current())
    return () => packs.delete(k)
  }, [])
}

/** Pestañas que ya están en otra ventana: al cerrarse aquí no se llevan por delante su copia de simulación. */
export const moved = new Set()

export const newWindow = (label = null) => call('new_window', { label }).catch((e) => toast(e, 'error'))

/** Pasa la pestaña a la ventana que haya bajo el puntero (`drag`) o a una nueva, con todo lo que tenía. */
export async function moveTab(t, drag = false) {
  if (S.leaving) return
  document.activeElement?.closest('.td') && document.activeElement.blur() // la celda que se estaba escribiendo también va
  await new Promise((r) => setTimeout(r, 30))
  t = S.tabs.find((x) => x.id === t.id)
  if (!t) return
  const { was: _, ...tab } = t
  for (const [k, f] of packs) {
    const [id, part] = k.split('|')
    if (id !== t.id) continue
    const s = f()
    if (!s) return toast('Esta pestaña está trabajando. Espera a que termine, o detenla, y vuelve a intentarlo.')
    tab.was = { ...tab.was, [part]: s }
  }
  set({ leaving: t.id }) // lo que se escribiera ahora no llegaría a la otra
  try {
    if (!(await call('move_tab', { id: t.id, tab: wrap({ tab: { ...tab, temp: false }, pending: pending.get(t.id) ?? 0 }), drag }))) return
    moved.add(t.id)
    const i = S.tabs.findIndex((x) => x.id === t.id), tabs = S.tabs.filter((x) => x.id !== t.id)
    set({ tabs, active: S.active === t.id ? ((tabs[i] ?? tabs.at(-1))?.id ?? null) : S.active })
    pending.delete(t.id)
  } catch (e) { toast(`La pestaña se queda aquí. ${e}`, 'error') } finally { set({ leaving: null }) }
}

/** Recoge las pestañas que otra ventana manda a esta. */
let turn = Promise.resolve()
const takeTabs = () => (turn = turn.then(async () => {
  for (const s of await call('take_tabs')) {
    const { tab, pending: n } = unwrap(s)
    const ids = [...new Set([tab.conn, tab.a?.id, tab.b?.id].filter(Boolean))]
    if (ids.some((id) => !conn(id))) await loadConns()
    let ok = true
    for (const id of ids) ok &&= !!conn(id) && (await connect(id, null, true, null, true))
    if (!(await call('tab_taken', { id: tab.id, ok }))) continue
    moved.delete(tab.id)
    if (n) pending.set(tab.id, n)
    set({ tabs: [...S.tabs, tab], active: tab.id })
    if (tab.db && S.open[tab.conn]?.dbs.includes(tab.db)) expand(tab.conn, tab.db, true)
  }
}).catch((e) => toast(e, 'error')))

/** Al arrancar la app: las otras ventanas que quedaron abiertas también vuelven. */
export function reopen() {
  if (ME !== 'main') return
  for (const label of unloaded()) newWindow(label)
}

/** Al cerrar una ventana habiendo otras: suelta sus conexiones y aparta sus consultas, para no perderlas. */
export async function leaveWindow() {
  if ((await getAllWebviewWindows()).length < 2) return
  park()
  const all = S.tabs.flatMap((t) => [...new Set([t.conn, t.a?.id, t.b?.id])].filter((id) => S.open[id]).map((id) => call('close_tab', { id, tab: t.id })))
  await Promise.race([Promise.allSettled(all), new Promise((r) => setTimeout(r, 1500))])
}

/** Avisos entre ventanas. `files`: qué hacer cuando Windows abre un archivo. */
export function linkWindows(files) {
  // Solo los avisos para esta ventana: `listen` a secas oye también los dirigidos a las demás
  const own = getCurrentWebviewWindow()
  const off = [own.listen('open-file', files), own.listen('tabs', takeTabs), listen('conns', (e) => { if (e.payload !== ME) { loadConns(); loadProjects() } })]
  const sync = (e) => {
    if (!['history', 'favorites', 'prefs', 'theme'].includes(e.key) || !e.newValue) return
    set({ [e.key]: JSON.parse(e.newValue) })
    if (e.key === 'theme' || e.key === 'prefs') applyTheme()
  }
  addEventListener('storage', sync)
  takeTabs()
  return () => { off.forEach((u) => u.then((f) => f())); removeEventListener('storage', sync) }
}
