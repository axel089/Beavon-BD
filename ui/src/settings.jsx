import { useEffect, useRef, useState } from 'preact/hooks'
import { getVersion } from '@tauri-apps/api/app'
import { CircleQuestionMark, Footprints, Info, Keyboard, Sparkles, SquareTerminal, SunMoon, Table2 } from 'lucide-preact'
import { HELP, showTour, tourOf } from './help.js'
import { AiPage } from './ai.jsx'
import { AUTHOR, NAME, RIGHTS } from './brand.js'
import { Logo } from './sidebar.jsx'
import { S, persist, set, setPref, setTheme, toast } from './store.js'
import { Topic, Btn, Modal, Row, Segmented, Select, Switch } from './ui.jsx'
import { num, plural } from './values.js'

const Look = () => (
  <div>
    <h3>Apariencia</h3>
    <Row title="Tema"><Segmented label="Tema" value={S.theme} onChange={setTheme} items={[['system', 'Sistema'], ['light', 'Claro'], ['dark', 'Oscuro']]} /></Row>
    <Row title="Animaciones" note="Al desactivarlas, paneles, menús y diálogos cambian al instante."><Switch label="Animaciones" checked={S.prefs.motion} onChange={(v) => setPref('motion', v)} /></Row>
  </div>
)

const Data = () => (
  <div>
    <h3>Tablas</h3>
    <Row title="Densidad de la rejilla" note="Alto de cada fila en las tablas y en los resultados."><Segmented label="Densidad de la rejilla" value={S.prefs.density} onChange={(v) => setPref('density', v)} items={[['compact', 'Compacta'], ['normal', 'Normal'], ['wide', 'Amplia']]} /></Row>
    <Row title="Filas por página" note="Se aplica al cambiar de página o al actualizar la tabla."><Select label="Filas por página" value={S.prefs.page} onChange={(v) => setPref('page', v)} items={[100, 250, 500, 1000, 2000].map((n) => [n, num(n)])} /></Row>
  </div>
)

const Sql = () => (
  <div>
    <h3>Editor SQL</h3>
    <Row title="Tamaño del texto"><Select label="Tamaño del texto" value={S.prefs.code} onChange={(v) => setPref('code', v)} items={[[12, 'Pequeño'], [13.5, 'Normal'], [15, 'Grande'], [17, 'Muy grande']]} /></Row>
    <Row title="Ajustar líneas largas" note="Las líneas que no caben continúan debajo en vez de desplazarse."><Switch label="Ajustar líneas largas" checked={S.prefs.wrap} onChange={(v) => setPref('wrap', v)} /></Row>
    <Row title="Autocompletar en mayúsculas" note="Escribe SELECT, FROM y las demás palabras de SQL en mayúsculas."><Switch label="Autocompletar en mayúsculas" checked={S.prefs.upper} onChange={(v) => setPref('upper', v)} /></Row>
    <h3>Consultas</h3>
    <Row title="Volver a abrir lo que dejaste" note="Al abrir Beavon vuelve a conectar y recupera las pestañas y las consultas sin guardar."><Switch label="Volver a abrir lo que dejaste" checked={S.prefs.drafts} onChange={(v) => setPref('drafts', v)} /></Row>
    <Row title="Historial" note={S.history.length ? `${plural(S.history.length, 'consulta guardada', 'consultas guardadas')} en este equipo.` : 'No hay consultas guardadas.'}><Btn disabled={!S.history.length} onClick={() => { set({ history: [] }); persist('history', []); toast('Historial borrado.') }}>Borrar historial</Btn></Row>
  </div>
)

const KEYS = [
  ['General', [['Buscar tablas, bases de datos y conexiones', 'Ctrl K'], ['Buscar un texto en toda la base de datos', 'Ctrl Mayús F'], ['Nueva consulta', 'Ctrl T'], ['Nueva ventana', 'Ctrl Mayús N'], ['Abrir archivo SQL', 'Ctrl O'], ['Mostrar u ocultar la barra lateral', 'Ctrl B'], ['Configuración', 'Ctrl ,'], ['Ayuda', 'F1'], ['Pestaña siguiente / anterior', 'Ctrl Tab / Ctrl Mayús Tab'], ['Cerrar pestaña', 'Ctrl W']]],
  ['Tablas', [['Editar celda', 'Intro o F2'], ['Abrir valor completo', 'Mayús Intro'], ['Poner NULL', 'Ctrl Mayús N'], ['Buscar en las filas', 'Ctrl F'], ['Pegar desde Excel', 'Ctrl V'], ['Ir a la fila relacionada', 'Ctrl clic'], ['Guardar cambios', 'Ctrl S'], ['Actualizar', 'F5']]],
  ['Consultas', [['Ejecutar la sentencia del cursor o la selección', 'Ctrl Intro'], ['Ejecutar todo', 'Ctrl Mayús Intro o F9'], ['Buscar en el editor', 'Ctrl F'], ['Buscar y reemplazar', 'Ctrl H'], ['Dar formato', 'Mayús Alt F'], ['Comentar línea', 'Ctrl 7'], ['Guardar una rutina', 'Ctrl S']]],
]
const Keys = () => <div>{KEYS.map(([t, l]) => [<h3 key={t}>{t}</h3>, <div class="keys" key={`${t}l`}>{l.map(([a, b]) => [<span key={a}>{a}</span>, <kbd key={`${a}k`}>{b}</kbd>])}</div>])}</div>

/** Los recorridos, en el orden en que conviene verlos: un tema de cada uno. */
const TOURS = [['conns', 'Primeros pasos'], ['db', 'La ficha de una BD'], ['data', 'Una tabla'], ['sql', 'Consultas'], ['ai', 'Asistente'], ['simulate', 'Simulaciones'], ['compare', 'Comparar'], ['versions', 'Versiones'], ['export', 'Exportar'], ['diagram', 'Diagrama'], ['view', 'Vistas y rutinas'], ['hunt', 'Buscar en la BD'], ['procs', 'Procesos'], ['users', 'Usuarios']]
const startTour = (id) => { S.dialog.done(); showTour(id, true) }

function HelpPage() {
  const [q, setQ] = useState('')
  const plain = (s) => s.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase()
  const hits = Object.entries(HELP).filter(([, [, title, text, steps = []]]) => plain([title, ...text, ...steps].join(' ')).includes(plain(q.trim())))
  return (
    <div class="topics">
      <input type="search" value={q} placeholder="¿Qué quieres saber?" aria-label="Buscar en la ayuda" onInput={(e) => setQ(e.currentTarget.value)} />
      {!q.trim() && <section><h3>Recorridos paso a paso</h3><p class="dim">Te llevan a la pantalla y señalan para qué sirve cada parte. No cambian nada.</p><div class="tours">{TOURS.map(([k, t]) => <Btn key={k} icon={Footprints} onClick={() => startTour(k)}>{t}</Btn>)}</div>
        <Row title="Ofrecer recorridos" note="La primera vez que entras en una pantalla, un aviso te lo propone."><Switch label="Ofrecer recorridos" checked={S.prefs.tours} onChange={(v) => setPref('tours', v)} /></Row></section>}
      {[...new Set(hits.map(([, t]) => t[0]))].map((g) => <section key={g}><h3>{g}</h3>{hits.filter(([, t]) => t[0] === g).map(([k, [, title, text, steps]]) => <details key={k} open={hits.length < 4}><summary>{title}</summary><Topic text={text} steps={steps} tour={q.trim() && tourOf(k) && (() => startTour(k))} /></details>)}</section>)}
      {!hits.length && <p class="dim">Nada sobre «{q}». Prueba con otra palabra.</p>}
    </div>
  )
}

function About() {
  const [v, setV] = useState('')
  useEffect(() => { getVersion().then(setV) }, [])
  return (
    <div class="about">
      <Logo size={72} />
      <h2>{NAME}</h2>
      <p>Administrador visual de bases de datos MySQL, MariaDB, PostgreSQL y SQLite.</p>
      <p class="dim">Versión {v}</p>
      <p>Desarrollado por <b>{AUTHOR}</b></p>
      <p class="dim">{RIGHTS}</p>
    </div>
  )
}

const PAGES = [['look', 'Apariencia', SunMoon, Look], ['data', 'Tablas', Table2, Data], ['sql', 'Consultas', SquareTerminal, Sql], ['ai', 'Asistente', Sparkles, AiPage], ['help', 'Ayuda', CircleQuestionMark, HelpPage], ['keys', 'Atajos', Keyboard, Keys], ['about', 'Acerca de', Info, About]]

export function SettingsDialog({ page = 'look', done }) {
  const [at, setAt] = useState(page)
  const nav = useRef()
  const Page = PAGES.find(([k]) => k === at)[3]
  const key = (e) => {
    const d = { ArrowUp: -1, ArrowDown: 1 }[e.key]
    if (!d) return
    e.preventDefault()
    const n = (PAGES.findIndex(([k]) => k === at) + d + PAGES.length) % PAGES.length
    setAt(PAGES[n][0])
    nav.current.children[n].focus()
  }
  return (
    <Modal title="Configuración" class="prefs" onClose={() => done()}>
      <nav role="tablist" aria-orientation="vertical" aria-label="Secciones" ref={nav} onKeyDown={key}>
        {PAGES.map(([k, t, I]) => <button type="button" role="tab" key={k} aria-selected={k === at} tabIndex={k === at ? 0 : -1} data-focus={k === at || undefined} onClick={() => setAt(k)}><I size={16} strokeWidth={1.75} />{t}</button>)}
      </nav>
      <div class="sheet" role="tabpanel" key={at}><Page /></div>
    </Modal>
  )
}
