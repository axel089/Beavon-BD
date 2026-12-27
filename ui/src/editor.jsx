import { useEffect, useLayoutEffect, useRef } from 'preact/hooks'
import { Compartment, EditorState, Prec } from '@codemirror/state'
import { EditorView, drawSelection, highlightActiveLine, keymap, lineNumbers, placeholder } from '@codemirror/view'
import { defaultKeymap, history, historyKeymap, isolateHistory, indentWithTab, toggleComment } from '@codemirror/commands'
import { bracketMatching, HighlightStyle, syntaxHighlighting } from '@codemirror/language'
import { autocompletion, insertCompletionText, closeBrackets, closeBracketsKeymap, completionKeymap } from '@codemirror/autocomplete'
import { openSearchPanel, search, searchKeymap } from '@codemirror/search'
import { MySQL, PostgreSQL, SQLite, keywordCompletionSource, sql } from '@codemirror/lang-sql'
import { tags as t } from '@lezer/highlight'
import { S, conn as connOf, toast } from './store.js'
import { catalog } from './complete.js'
import { format } from './format.js'
import { functions, suggest } from './suggest.js'

const dialects = { mysql: MySQL, postgres: PostgreSQL, sqlite: SQLite }

const colors = syntaxHighlighting(HighlightStyle.define([
  { tag: [t.keyword, t.operatorKeyword, t.modifier], color: 'var(--syn-key)', fontWeight: 600 },
  { tag: [t.string, t.special(t.string)], color: 'var(--syn-str)' },
  { tag: [t.number, t.bool, t.null], color: 'var(--syn-num)' },
  { tag: [t.lineComment, t.blockComment], color: 'var(--text3)', fontStyle: 'italic' },
  { tag: [t.typeName, t.standard(t.name)], color: 'var(--syn-type)' },
]))

/** Palabras y funciones del motor; las funciones dejan el cursor entre los paréntesis. */
const words = {}
function engineWords(engine, upper) {
  return (words[engine + upper] ??= (() => {
    const fn = functions(engine), known = new Set(fn)
    const put = (view, c, from, to) => view.dispatch({ ...insertCompletionText(view.state, `${c.label}()`, from, to), selection: { anchor: from + c.label.length + 1 } })
    const calls = fn.map((f) => ({ label: upper ? f.toUpperCase() : f, detail: 'función', type: 'function', apply: put }))
    const keys = keywordCompletionSource(dialects[engine], upper, (label, type) => ({ label, type, boost: -1 }))
    return (ctx) => [...calls, ...(keys(ctx)?.options ?? []).filter((o) => !known.has(o.label.toLowerCase()))]
  })())
}
const swallow = (n, text) => (view, c, from, to) => view.dispatch(insertCompletionText(view.state, text, from, Math.min(to + n, view.state.doc.length)))
/** `now` devuelve la conexión y la base del editor en ese momento. */
const source = (now) => async (ctx) => {
  const { engine, conn, db: base } = now()
  const db = connOf(conn)?.engine === 'sqlite' ? 'main' : base
  // Si la base tarda en responder, se ofrecen ya las palabras y los nombres llegan con la siguiente tecla
  const wait = new Promise((done) => setTimeout(done, 700))
  const tables = await Promise.race([catalog(conn, db), wait])
  const at = { text: ctx.state.doc.toString(), pos: ctx.pos, engine, db, tables: tables ?? [], dbs: S.open[conn]?.dbs, explicit: ctx.explicit }
  let r = suggest(at)
  if (r?.load) r = suggest({ ...at, other: { [r.load]: (await Promise.race([catalog(conn, r.load), wait])) ?? [] } })
  if (!r || ctx.aborted) return null
  const options = r.options.map((o) => ({ ...o, apply: r.eat ? swallow(r.eat, o.apply) : o.apply }))
  return { from: r.from, options: r.words ? [...options, ...engineWords(engine, S.prefs.upper)(ctx)] : options, validFor: tables && !r.eat ? /^[`"[]?[\p{L}\p{N}_$]*$/u : undefined }
}
const lang = (engine) => sql({ dialect: dialects[engine] })

const PHRASES = { Find: 'Buscar', Replace: 'Cambiar por', next: 'Siguiente', previous: 'Anterior', all: 'Seleccionar todas', 'match case': 'Mayúsculas', regexp: 'Expresión regular', 'by word': 'Palabra entera', replace: 'Cambiar', 'replace all': 'Cambiar todas', close: 'Cerrar', 'current match': 'coincidencia actual', 'on line': 'en la línea', 'replaced match on line $': 'cambiada en la línea $', 'replaced $ matches': '$ cambiadas', 'Go to line': 'Ir a la línea', go: 'Ir' }
/** Da formato a la selección o, si no hay, a todo. */
function tidy(view, engine) {
  const { from, to, empty } = view.state.selection.main
  const [a, b] = empty ? [0, view.state.doc.length] : [from, to]
  const was = view.state.sliceDoc(a, b), now = format(was, engine, S.prefs.upper)
  if (now === null) toast('Las rutinas y los triggers se dejan como están: reordenarlos podría estropearlos.')
  else if (now && now !== was) view.dispatch({ changes: { from: a, to: b, insert: now }, selection: empty ? { anchor: Math.min(from, now.length) } : { anchor: a, head: a + now.length }, annotations: isolateHistory.of('full') })
  view.focus()
  return true
}
const replacing = (view) => {
  openSearchPanel(view)
  requestAnimationFrame(() => view.dom.querySelector('.cm-search [name=replace]')?.select())
  return true
}

/** Con `conn` y `db` propone también tablas y campos. */
export function Editor({ engine, conn, db, value, onChange, onRun, readOnly, fixed, api, label = 'Editor SQL' }) {
  const box = useRef()
  const cb = useRef()
  cb.current = { onChange, onRun, engine, conn, db }
  const cm = useRef()
  const slot = useRef(new Compartment())
  const fold = useRef(new Compartment())

  // Antes que los efectos del padre: si este se vuelve a pintar enseguida, los suyos corren primero y necesitan `api`
  useLayoutEffect(() => {
    const run = (all) => () => (cb.current.onRun?.(all), true)
    const view = new EditorView({
      parent: box.current,
      state: EditorState.create({
        doc: value,
        extensions: [
          slot.current.of(lang(engine)),
          colors,
          EditorView.contentAttributes.of({ 'aria-label': label }),
          ...(readOnly
            ? [EditorState.readOnly.of(true), EditorView.lineWrapping]
            : [
                Prec.highest(keymap.of([
                  { key: 'Mod-Enter', run: run(false) },
                  { key: 'Mod-Shift-Enter', run: run(true) },
                  { key: 'F9', run: run(true) },
                  { key: 'Mod-7', run: toggleComment },
                  { key: 'Mod-h', run: replacing },
                  { key: 'Shift-Alt-f', run: (v) => fixed || tidy(v, cb.current.engine) },
                ])),
                fold.current.of(S.prefs.wrap ? EditorView.lineWrapping : []),
                lineNumbers(), history(), drawSelection(), highlightActiveLine(), bracketMatching(), closeBrackets(), autocompletion({ icons: false, maxRenderedOptions: 60, override: [source(() => cb.current)] }),
                search({ top: true }), EditorState.phrases.of(PHRASES), EditorState.readOnly.of(!!fixed),
                placeholder('Escribe una consulta. Ctrl + Intro la ejecuta.'),
                keymap.of([...searchKeymap, ...closeBracketsKeymap, ...completionKeymap, ...defaultKeymap, ...historyKeymap, indentWithTab]),
                EditorView.updateListener.of((u) => u.docChanged && cb.current.onChange?.(u.state.doc.toString())),
              ]),
        ],
      }),
    })
    cm.current = view
    if (api) api.current = {
      text: () => view.state.doc.toString(),
      cursor: () => view.state.selection.main.head,
      selection: () => view.state.sliceDoc(view.state.selection.main.from, view.state.selection.main.to),
      set: (s) => { view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: s } }); view.focus() },
      /** Sustituye `old` por `sql`; si ya no está, lo añade al final sin perder lo escrito. */
      put: (sql, old) => {
        const text = view.state.doc.toString()
        const at = old ? text.indexOf(old) : -1
        const from = at < 0 ? text.trimEnd().length : at
        const insert = at < 0 && from ? `\n\n${sql}` : sql
        view.dispatch({ changes: { from, to: at < 0 ? text.length : at + old.length, insert }, selection: { anchor: from + insert.length }, scrollIntoView: true, annotations: isolateHistory.of('full') })
        view.focus()
      },
      format: () => tidy(view, cb.current.engine),
      find: () => replacing(view),
      focus: () => view.focus(),
    }
    return () => view.destroy()
  }, [])
  useEffect(() => { cm.current.dispatch({ effects: slot.current.reconfigure(lang(engine)) }) }, [engine])
  // Se adelanta la lectura de la base para que la primera sugerencia sea inmediata
  useEffect(() => { if (!readOnly && conn) catalog(conn, engine === 'sqlite' ? 'main' : db) }, [conn, db])
  useEffect(() => { if (!readOnly) cm.current.dispatch({ effects: fold.current.reconfigure(S.prefs.wrap ? EditorView.lineWrapping : []) }) }, [S.prefs.wrap])
  useEffect(() => {
    if (readOnly && cm.current.state.doc.toString() !== value) cm.current.dispatch({ changes: { from: 0, to: cm.current.state.doc.length, insert: value } })
  }, [value])
  return <div class={`cm ${readOnly ? 'ro' : ''}`} ref={box} />
}
