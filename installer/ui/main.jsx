import '@fontsource-variable/hanken-grotesk'
import '../../ui/src/styles.css'
import './instalador.css'
import { Channel, invoke } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { ChevronDown, Minus, X } from 'lucide-preact'
import { render } from 'preact'
import { useEffect, useRef, useState } from 'preact/hooks'
import { Btn, Check, IconBtn, Row } from '../../ui/src/ui.jsx'
import logo from '../../icons/128x128@2x.png'

const ventana = getCurrentWindow()
const mb = (n) => (n / 1e6).toLocaleString('es', { minimumFractionDigits: 1, maximumFractionDigits: 1 })

const oscuro = matchMedia('(prefers-color-scheme: dark)')
const tema = () => { document.documentElement.dataset.theme = oscuro.matches ? 'dark' : 'light' }
oscuro.addEventListener('change', tema)
tema()
// El foco inicial no se dibuja hasta que se usa el teclado, como en el resto de Windows
addEventListener('keydown', () => document.body.classList.add('teclado'), { once: true })

/** El logo es la barra de progreso: se colorea de abajo arriba con lo que ya está en el disco. */
const Marca = ({ parte, estado }) => (
  <div class={`marca ${estado}`} aria-hidden="true">
    <img src={logo} alt="" draggable={false} />
    <img src={logo} alt="" draggable={false} style={{ clipPath: `inset(${(1 - parte) * 100}% 0 0 0)` }} />
  </div>
)

function App({ e }) {
  const [paso, setPaso] = useState('inicio') // inicio | copiando | abierta | final | fallo
  const [carpeta, setCarpeta] = useState(e.carpeta)
  const [escritorio, setEscritorio] = useState(e.escritorio)
  const [sql, setSql] = useState(e.sql)
  const [opciones, setOpciones] = useState(false)
  const [avance, setAvance] = useState(null)
  const [fallo, setFallo] = useState(null)
  const [espera, setEspera] = useState(false) // cancelando, o esperando a que la app se cierre
  const [aviso, setAviso] = useState('')
  const caja = useRef()

  // Cada pantalla empieza en su botón principal y se anuncia al lector de pantalla
  useEffect(() => { (caja.current.querySelector('.btn.pri') ?? caja.current.querySelector('h1')).focus() }, [paso])

  const instalar = async () => {
    setPaso('copiando'); setAvance(null); setEspera(false); setAviso('')
    const canal = new Channel()
    canal.onmessage = setAvance
    try {
      await invoke('instalar_app', { pedido: { carpeta, escritorio, sql }, avance: canal })
      if (sql && (await invoke('sql_de_otro'))) setAviso('Windows abre ahora los .sql con otro programa. Para cambiarlo, haz clic derecho en uno y elige Abrir con.')
      setPaso('final')
    } catch (x) {
      setEspera(false)
      if (x.tipo === 'cancelada') return setPaso('inicio')
      if (x.tipo === 'abierta') return setPaso('abierta')
      setFallo(x.tipo ? x : { tipo: 'otro', texto: String(x) })
      setPaso('fallo')
    }
  }
  const elegir = async () => {
    const dir = await invoke('elegir', { actual: carpeta })
    if (dir) { setCarpeta(dir); setPaso('inicio'); setOpciones(true) }
  }

  // Con la app abierta se sigue solo en cuanto se cierra, la cierre quien la cierre
  useEffect(() => {
    if (paso !== 'abierta') return
    const t = setInterval(async () => { if (!(await invoke('abierta', { carpeta }))) { clearInterval(t); instalar() } }, 500)
    return () => clearInterval(t)
  }, [paso])
  const cerrarApp = async () => {
    setEspera(true)
    if (!(await invoke('cerrar_app', { carpeta }))) { setEspera(false); setAviso('No se encuentra su ventana. Ciérralo tú, o espera si otro programa lo está revisando.') }
  }

  const a = avance ?? { descomprimido: 0, copiado: 0, total: e.tamano }
  const parte = paso === 'copiando' ? (a.descomprimido + a.copiado) / (2 * a.total) : 1
  const actualiza = e.previa !== null
  const igual = e.previa === e.version

  return (
    <>
      <header data-tauri-drag-region>
        <IconBtn icon={Minus} label="Minimizar" onClick={() => ventana.minimize()} />
        <IconBtn icon={X} label={paso === 'copiando' ? 'Cancelar la instalación' : 'Cerrar'} onClick={() => ventana.close()} />
      </header>
      <main ref={caja} class={opciones && paso === 'inicio' ? 'plegado' : ''}>
        <Marca parte={parte} estado={paso} />
        <section key={paso}>
          {paso === 'inicio' && (
            <>
              <h1 tabIndex={-1}>{!actualiza ? 'Instalar Beavon' : igual ? 'Reinstalar Beavon' : e.mas_nueva ? 'Volver a una versión anterior' : 'Actualizar Beavon'}</h1>
              <p>{!actualiza ? 'Tus bases de datos MySQL, PostgreSQL y SQLite en una sola app.'
                : igual ? `Ya tienes la versión ${e.version}. Tus conexiones y ajustes se conservan.`
                : `${e.mas_nueva ? 'Tienes una más nueva: pasarás' : 'Pasarás'} de la ${e.previa} a la ${e.version}. Tus conexiones y ajustes se conservan.`}</p>
              <div class="acciones">
                <Btn kind="pri" onClick={instalar}>{!actualiza ? 'Instalar' : igual ? 'Reinstalar' : e.mas_nueva ? `Instalar la ${e.version}` : 'Actualizar'}</Btn>
                <Btn kind="ghost" aria-expanded={opciones} onClick={() => setOpciones(!opciones)}>Opciones<ChevronDown class="caret" size={14} /></Btn>
              </div>
              {opciones && (
                <div class="opciones">
                  <Row title="Carpeta" note={<span title={carpeta}><bdi>{carpeta}</bdi></span>}>
                    {actualiza ? <small class="dim">Donde ya está</small> : <Btn onClick={elegir}>Cambiar</Btn>}
                  </Row>
                  <Check checked={escritorio} onChange={setEscritorio}>Acceso directo en el escritorio</Check>
                  <Check checked={sql} onChange={setSql}>Abrir los archivos .sql con Beavon</Check>
                </div>
              )}
            </>
          )}
          {paso === 'copiando' && (
            <>
              <h1 tabIndex={-1}>{actualiza ? 'Actualizando' : 'Instalando'}</h1>
              <p role="progressbar" aria-label="Instalación" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(parte * 100)}>
                {a.copiado ? `Copiando ${mb(a.copiado)} de ${mb(a.total)} MB` : a.descomprimido ? `Descomprimiendo ${mb(a.descomprimido)} de ${mb(a.total)} MB` : 'Preparando'}
              </p>
              <div class="acciones"><Btn busy={espera} onClick={() => { setEspera(true); invoke('cancelar') }}>{espera ? 'Cancelando' : 'Cancelar'}</Btn></div>
            </>
          )}
          {paso === 'abierta' && (
            <>
              <h1 tabIndex={-1}>Beavon está abierto</h1>
              <p>Hay que cerrarlo para continuar. Si tienes cambios sin guardar, te preguntará antes.</p>
              <div class="acciones">
                <Btn kind="pri" busy={espera} onClick={cerrarApp}>{espera ? 'Esperando a que se cierre' : 'Cerrar Beavon'}</Btn>
                <Btn kind="ghost" onClick={() => { setEspera(false); setAviso(''); setPaso('inicio') }}>Volver</Btn>
              </div>
            </>
          )}
          {paso === 'final' && (
            <>
              <h1 tabIndex={-1}>Beavon está listo</h1>
              <p>{sql && !aviso ? 'Lo tienes en el menú Inicio. Tus archivos .sql también se abren con él.' : 'Lo tienes en el menú Inicio.'}</p>
              <div class="acciones">
                <Btn kind="pri" onClick={() => invoke('abrir', { carpeta }).catch((x) => setAviso(String(x)))}>Abrir Beavon</Btn>
                <Btn kind="ghost" onClick={() => ventana.close()}>Cerrar</Btn>
              </div>
            </>
          )}
          {paso === 'fallo' && (
            <>
              <h1 tabIndex={-1}>No se pudo instalar</h1>
              <p role="alert" class="motivo">{fallo.texto}</p>
              <div class="acciones">
                <Btn kind="pri" onClick={instalar}>Reintentar</Btn>
                {fallo.tipo === 'carpeta' && !actualiza ? <Btn onClick={elegir}>Elegir otra carpeta</Btn> : <Btn kind="ghost" onClick={() => setPaso('inicio')}>Volver</Btn>}
              </div>
            </>
          )}
          {aviso && <p class="note" role="status">{aviso}</p>}
        </section>
      </main>
      <footer>
        {paso === 'inicio' && !opciones && <p>Versión {e.version} · ocupa {mb(e.tamano)} MB · sin permisos de administrador</p>}
        {paso === 'inicio' && <small>{CREDITO}</small>}
      </footer>
    </>
  )
}

const raiz = document.getElementById('app')
invoke('estado')
  .then((e) => render(<App e={e} />, raiz), (x) => render(<main><p class="note err">No se pudo iniciar el instalador: {String(x)}</p></main>, raiz))
  .finally(async () => { await document.fonts.ready; await ventana.show(); ventana.setFocus() })
