import './ai.css'
import { useEffect, useRef, useState } from 'preact/hooks'
import { ArrowUp, Copy, CornerDownLeft, Eye, FolderOpen, MessageSquareText, RefreshCw, Settings, Sparkles, Square, SquareArrowOutUpRight, TriangleAlert, X } from 'lucide-preact'
import { S, ask, call, conn, set, toast } from './store.js'
import { pickOpen } from './files.js'
import { Editor } from './editor.jsx'
import { Btn, Check, Combo, Help, IconBtn, Modal, Row, Segmented, Select, Switch } from './ui.jsx'
import { num } from './values.js'

const name = (ai) => ({ claude: 'Claude Code', codex: 'Codex' })[ai.now] ?? `la API de ${ai.company}`
/** Proveedores que mandan lo que reciben a modelos de otras empresas. */
const OTHERS = {
  openrouter: 'OpenRouter reenvía lo que envías a la empresa del modelo que elijas.',
  together: 'Together AI ejecuta modelos de otras empresas.',
  siliconflow: 'SiliconFlow ejecuta modelos de otras empresas.',
}
const others = (ai) => (ai.now === 'api' && OTHERS[ai.provider]) || ''

const load = async () => { try { set({ ai: await call('ai_settings') }) } catch (e) { toast(e, 'error') } }
async function save(patch) {
  let ok = true
  try { await call('ai_save', { settings: { ...S.ai, ...patch } }) } catch (e) { ok = false; toast(e, 'error') }
  await load()
  return ok
}

/** Pide permiso la primera vez que algo va a salir hacia cada empresa. */
async function permit() {
  const { company, accepted } = S.ai
  // Sin empresa («otra» sin dirección) no hay a dónde enviar: el error lo dice Rust
  if (!company || accepted.includes(company)) return true
  const ok = await ask('confirm', {
    title: `El asistente envía datos a ${company}`,
    text: `Usa ${name(S.ai)}. ${others(S.ai)} Se envían el tipo de base de datos (MySQL, PostgreSQL o SQLite), los nombres de tablas y campos, sus tipos y llaves, y lo que escribas. Nunca se envían filas, contraseñas, el servidor ni el usuario. En «Ver qué se envía» está el texto exacto.`,
    action: `Aceptar y enviar a ${company}`,
  })
  if (ok) await save({ accepted: [...accepted, company] })
  return !!ok
}

/** Botón para el mensaje de error de una consulta. */
export const Fix = ({ tab, sql, error }) => S.ai?.on && (
  <Btn icon={Sparkles} onClick={() => dispatchEvent(new CustomEvent('ai-fix', { detail: { tab: tab.id, sql, error } }))}>Corregir</Btn>
)

/** Barra del asistente. El SQL que devuelve solo se enseña: nunca se ejecuta desde aquí. */
/** `sim`: en una simulación, donde lo propuesto solo toca la copia. */
export function Assist({ tab, api, sim }) {
  const { conn: id, db } = tab
  const [text, setText] = useState('')
  const [busy, setBusy] = useState(false)
  const [secs, setSecs] = useState(0)
  const [out, setOut] = useState(null) // { ask, answer } o { ask, error }
  const [fix, setFix] = useState(null) // { sql, error, include }
  const [look, setLook] = useState(null)
  const run = useRef(0)

  useEffect(() => {
    if (!S.ai) load()
    const f = ({ detail: d }) => { if (d.tab === tab.id) { setOut(null); setFix({ sql: d.sql, error: d.error, include: false }) } }
    addEventListener('ai-fix', f)
    return () => { removeEventListener('ai-fix', f); run.current = -1; call('ai_cancel', { tab: tab.id }) }
  }, [])
  useEffect(() => {
    if (!busy) return
    setSecs(0)
    const t = setInterval(() => setSecs((n) => n + 1), 1000)
    return () => clearInterval(t)
  }, [busy])
  if (!S.ai?.on) return null

  const ofFix = () => ({ mode: 'fix', sql: fix.sql, error: fix.include ? fix.error : '' })
  const next = () => (fix ? ofFix() : { mode: 'ask', text })
  const send = async (q) => {
    if (busy || !(await permit())) return
    const n = ++run.current
    setBusy(true)
    setOut(null)
    let r
    try { r = { ask: q, answer: await call('ai_ask', { id, tab: tab.id, db: db ?? '', ask: q }) } } catch (e) { r = { ask: q, error: String(e) } }
    if (run.current !== n) return
    setOut(r)
    setBusy(false)
    if (r.answer) setFix(null)
  }
  const stop = () => { run.current++; setBusy(false); call('ai_cancel', { tab: tab.id }) }
  const explain = () => {
    const sql = api.current.selection().trim() || api.current.text().trim()
    if (!sql) return toast('Escribe primero una consulta en el editor.')
    setFix(null)
    send({ mode: 'explain', sql })
  }
  const show = async (q) => { try { setLook(await call('ai_preview', { id, tab: tab.id, db: db ?? '', ask: q })) } catch (e) { toast(e) } }
  const put = (a) => { api.current.put(a.sql, out.ask.sql); setOut(null); setText('') }
  const a = out?.answer
  return (
    <section class="ai" aria-label="Asistente">
      <form class="ai-ask" onSubmit={(e) => { e.preventDefault(); if (text.trim()) { setFix(null); send({ mode: 'ask', text }) } }}>
        <Sparkles size={16} strokeWidth={1.75} />
        <input value={text} disabled={busy} aria-label="Pide una consulta en español" placeholder={sim ? 'Pide un cambio para probarlo en la copia' : 'Pide una consulta en español'} onInput={(e) => setText(e.currentTarget.value)} />
        {busy ? <><span class="dim ai-wait" role="status"><span class="spin" />Pensando… {secs} s</span><Btn icon={Square} onClick={stop}>Cancelar</Btn></> : <>
          <Btn icon={Eye} kind="ghost" disabled={!text.trim()} onClick={() => show({ mode: 'ask', text })}>Ver qué se envía</Btn><Help id="ai" />
          <Btn icon={MessageSquareText} kind="ghost" title="Explica la selección o, si no hay, todo el editor" onClick={explain}>Explicar</Btn>
          <Btn icon={ArrowUp} kind="pri" type="submit" disabled={!text.trim()}>Pedir</Btn>
        </>}
      </form>
      {fix && !busy && (
        <div class="ai-out">
          <p>Corregir la consulta. El mensaje de error puede contener datos de tus filas, así que solo se envía si lo marcas:</p>
          <pre class="code">{fix.error}</pre>
          <Check checked={fix.include} onChange={(include) => setFix({ ...fix, include })}>Enviar también este mensaje de error</Check>
          <div class="ai-foot"><Btn icon={Eye} kind="ghost" onClick={() => show(next())}>Ver qué se envía</Btn><span class="grow" /><Btn onClick={() => { setFix(null); setOut(null) }}>Cancelar</Btn><Btn icon={Sparkles} kind="pri" onClick={() => send(ofFix())}>Corregir</Btn></div>
        </div>
      )}
      {out && !busy && (
        <div class="ai-out" aria-live="polite">
          {out.error ? <p class="note err" role="alert">{out.error}</p> : <>
            {a.risk && <p class={`note ${sim ? '' : 'err'} ai-risk`} role="alert"><TriangleAlert size={16} strokeWidth={1.75} />{sim ? `Este cambio ${a.risk === 'delete' ? 'borra datos o estructura' : 'modifica datos o estructura'} en la copia. La base de datos real no cambia hasta que lo apliques.` : a.risk === 'delete' ? 'Esta consulta borra datos o estructura. Revísala bien antes de ejecutarla.' : 'Esta consulta modifica la base de datos. Revísala antes de ejecutarla.'}</p>}
            {a.sql && <Editor key={a.sql} readOnly engine={conn(id).engine} value={a.sql} label="Consulta propuesta" />}
            {a.text && <p class="ai-text">{a.text}</p>}
            {!a.sql && out.ask.mode !== 'explain' && <p class="dim">No propuso ninguna consulta. Prueba a pedirlo de otra forma.</p>}
          </>}
          <div class="ai-foot">
            {out.error ? <Btn icon={Settings} kind="ghost" onClick={() => ask('settings', { page: 'ai' })}>Configurar</Btn>
              : <span class={`dim ${a.sent < a.total ? '' : 'ai-by'}`}>{a.sent < a.total ? `Se enviaron ${num(a.sent)} de ${num(a.total)} tablas, las más parecidas a tu petición. ` : ''}Respuesta de {name(S.ai)}.</span>}
            <Btn icon={Eye} kind="ghost" onClick={() => show(out.ask)}>Ver qué se envió</Btn>
            <span class="grow" />
            {a?.sql ? <><IconBtn icon={Copy} label="Copiar" onClick={() => navigator.clipboard.writeText(a.sql).then(() => toast('SQL copiado.'))} /><Btn onClick={() => setOut(null)}>Descartar</Btn><Btn icon={CornerDownLeft} kind="pri" onClick={() => put(a)}>Poner en el editor</Btn></> : <Btn icon={X} onClick={() => setOut(null)}>Cerrar</Btn>}
          </div>
        </div>
      )}
      {look && <Sent look={look} done={() => setLook(null)} />}
    </section>
  )
}

const Sent = ({ look, done }) => (
  <Modal title="Qué se envía" wide onClose={done} foot={<Btn kind="pri" onClick={done}>Cerrar</Btn>}>
    <p>Este es el texto completo que va a {look.company}.{look.sent < look.total && ` La base de datos tiene ${num(look.total)} tablas y no caben todas: van las ${num(look.sent)} más parecidas a tu petición.`}</p>
    <pre class="code tall">{`${look.system}\n\n${look.prompt}`}</pre>
    {S.ai.now !== 'api' && <p class="dim">{name(S.ai)} añade por su cuenta datos técnicos: su versión, la de Windows, la fecha, una carpeta vacía de trabajo y los identificadores de tu equipo y tu sesión.</p>}
  </Modal>
)

const MODELS = [['claude-opus-5-6', 'Opus 5.6', { note: 'el más capaz' }], ['claude-sonnet-5-6', 'Sonnet 5.6', { note: 'más barato' }], ['claude-haiku-5-5', 'Haiku 5.5', { note: 'el más barato' }]]
const ABOUT = {
  claude: 'Usa el Claude Code instalado en este equipo, con tu sesión. Necesita un plan de pago de Claude: la cuenta gratuita no incluye Claude Code.',
  codex: 'Usa el Codex instalado en este equipo, con tu sesión de ChatGPT, sin clave. Sirve con cuenta gratuita, con límite de uso. Para una clave de OpenAI, elige «Clave de API».',
  api: 'Usa una clave de API del proveedor que elijas, que se suele pagar por uso.',
}

/** Modelo de los proveedores que no son Anthropic: se elige de la lista o se escribe a mano. */
function Model({ ai, got, ready, reload }) {
  const id = ai.provider, saved = ai.models?.[id] ?? ''
  const [draft, setDraft] = useState(null)
  const typing = useRef(false)
  // Combo avisa en cada tecla: solo se guarda al elegir, con Enter o al salir
  const commit = async (m = draft) => {
    if (m === null) return
    if (m.trim() !== (S.ai.models?.[id] ?? '') && !(await save({ models: { ...S.ai.models, [id]: m.trim() } }))) return
    setDraft(null)
  }
  const note = got.loading ? 'Buscando los modelos…'
    : !ready ? `Pon la ${id === 'otra' ? 'dirección' : 'clave'} para ver los modelos.`
    : !saved ? (got.list?.length === 0 ? 'El proveedor no devolvió modelos. Escribe uno para terminar.' : 'Elige un modelo para terminar.')
    : 'Elige de la lista o escribe uno.'
  return (
    <>
      <Row title="Modelo" note={<span role="status">{note}</span>}>
        <div class="ai-model" onInputCapture={() => { typing.current = true }}
          onKeyDown={(e) => { if (e.key === 'Enter' && e.target.matches('input')) { e.preventDefault(); commit() } }}
          onfocusout={(e) => { if (e.target.matches('input')) commit() }}>
          <Combo label="Modelo" value={draft ?? saved} items={got.list ?? []} onChange={(m) => { setDraft(m); if (!typing.current) commit(m); typing.current = false }} />
          <IconBtn icon={RefreshCw} label="Actualizar lista" disabled={!ready || got.loading} onClick={reload} />
        </div>
      </Row>
      {got.error && <p class="note err" role="alert">{got.error}</p>}
    </>
  )
}

export function AiPage() {
  const [st, setSt] = useState(null)
  const [key, setKey] = useState('')
  const [url, setUrl] = useState(null) // lo escrito sin guardar
  const [got, setGot] = useState({}) // { of, loading, list, error }
  const asked = useRef(0)
  const ai = S.ai
  // `of` dice de quién es la lista: la de otro proveedor, región o dirección no se enseña
  const listed = ai?.on && ai.now === 'api' && ai.provider !== 'anthropic'
  const of = listed ? `${ai.provider} ${ai.china.includes(ai.provider)} ${ai.provider === 'otra' ? ai.url : ''}` : ''
  const ready = !!listed && (ai.provider === 'otra' ? !!ai.url : ai.has_key)
  const list = async () => {
    const n = ++asked.current
    if (!ready) return setGot({})
    const id = ai.provider
    setGot({ of, loading: true })
    try {
      const r = await call('ai_models')
      if (asked.current !== n) return
      setGot({ of, list: r.models })
      if (r.pick && !S.ai.models?.[id]) save({ models: { ...S.ai.models, [id]: r.pick } })
    } catch (e) { if (asked.current === n) setGot({ of, error: String(e) }) }
  }
  useEffect(() => { list() }, [of, ready, ai?.has_key])
  const check = async () => { setSt(null); try { setSt(await call('ai_status')) } catch (e) { setSt({ path: '', ready: false, note: String(e) }) } }
  useEffect(() => { ai ? check() : load().then(check) }, [])
  if (!ai) return <div><h3>Asistente</h3></div>
  const put = (p) => save(p).then(check)
  const move = (p) => { setKey(''); setUrl(null); put(p) }
  const saveUrl = async () => { if (url !== null && await save({ url: url.trim() })) { setKey(''); setUrl(null) } }
  const setSecret = async (k) => { try { await call('ai_key', { key: k }); setKey(''); toast(k ? 'Clave guardada.' : 'Clave borrada.') } catch (e) { toast(e, 'error') } await load(); check() }
  const pick = async () => { const p = await pickOpen('Programa', 'exe'); if (p) put({ [ai.now]: p }) }
  const api = ai.now === 'api'
  const other = api && ai.provider === 'otra'
  const prov = api && ai.providers.find((p) => p.id === ai.provider)
  return (
    <div>
      <h3>Asistente</h3>
      <Row title="Usar el asistente" note="Escribe consultas a partir de lo que pides en español, las explica y las corrige. Nunca las ejecuta."><Switch label="Usar el asistente" checked={ai.on} onChange={(on) => put({ on })} /></Row>
      {ai.on && <>
        <Row title="Con qué funciona" note={`${ABOUT[ai.now]}${ai.via ? '' : ' Se eligió solo, según lo que hay instalado en este equipo.'}`}><Segmented label="Con qué funciona" value={ai.now} onChange={(via) => put({ via })} items={[['claude', 'Claude'], ['codex', 'ChatGPT'], ['api', 'Clave de API']]} /></Row>
        {api ? <>
          <Row title="Proveedor" note={others(ai)}><Select label="Proveedor" value={ai.provider} items={ai.providers.map((p) => [p.id, p.name])} onChange={(provider) => move({ provider })} /></Row>
          {prov?.china && <Row title="Región de la clave" note="La clave de una región no vale en la otra."><Segmented label="Región de la clave" value={ai.china.includes(ai.provider) ? 'cn' : 'int'} items={[['int', 'Internacional'], ['cn', 'China']]} onChange={(r) => move({ china: r === 'cn' ? [...ai.china, ai.provider] : ai.china.filter((c) => c !== ai.provider) })} /></Row>}
          {other && <Row title="Dirección" note="Sirve cualquier servicio compatible con OpenAI, también Ollama o LM Studio en este equipo (http://localhost:11434/v1); ahí la clave es opcional.">
            <div class="ai-key"><input class="ai-url" type="url" value={url ?? ai.url} placeholder="https://ejemplo.com/v1" spellcheck={false} aria-label="Dirección" onInput={(e) => setUrl(e.currentTarget.value)} onKeyDown={(e) => { if (e.key === 'Enter') { e.preventDefault(); saveUrl() } }} /><Btn disabled={url === null || url.trim() === ai.url} onClick={saveUrl}>Guardar</Btn></div>
          </Row>}
          <Row title={other ? 'Clave de API' : `Clave de API de ${prov?.name}`} note={ai.has_key ? 'Hay una clave guardada en el Administrador de credenciales de Windows.' : other && !ai.url ? 'Primero guarda la dirección.' : 'Se guarda en el Administrador de credenciales de Windows.'}>
            {ai.has_key ? <Btn onClick={() => setSecret(null)}>Borrar clave</Btn> : <div class="ai-key"><input type="password" value={key} autocomplete="off" aria-label="Clave de API" disabled={other && !ai.url} onInput={(e) => setKey(e.currentTarget.value)} onKeyDown={(e) => { if (e.key === 'Enter') { e.preventDefault(); if (key.trim()) setSecret(key) } }} /><Btn disabled={!key.trim()} onClick={() => setSecret(key)}>Guardar</Btn></div>}
          </Row>
          {ai.provider === 'anthropic' ? <Row title="Modelo"><Select label="Modelo" value={ai.model} items={MODELS} onChange={(model) => put({ model })} /></Row>
            : <Model key={of} ai={ai} got={got.of === of ? got : {}} ready={ready} reload={list} />}
        </> : <>
          <Row title={st ? (st.ready ? 'Listo para usar' : 'Todavía no se puede usar') : 'Comprobando…'} note={st && <>{st.note}{st.path && <span class="ai-path">{st.path}</span>}</>}><IconBtn icon={RefreshCw} label="Comprobar de nuevo" onClick={check} /></Row>
          <Row title="Programa" note={ai[ai.now] ? 'Elegido por ti.' : 'Se busca solo en los sitios habituales.'}>
            <div class="ai-btns">{ai[ai.now] && <Btn onClick={() => put({ [ai.now]: '' })}>Buscar solo</Btn>}<Btn icon={FolderOpen} onClick={pick}>Elegir</Btn>{st && !st.path && <Btn icon={SquareArrowOutUpRight} onClick={() => call('ai_install', { via: ai.now }).catch((e) => toast(e, 'error'))}>Cómo instalarlo</Btn>}</div>
          </Row>
        </>}
        {ai.company && <Row title={`Permiso para enviar a ${ai.company}`} note={`Tipo de base de datos, nombres de tablas y campos, tipos, llaves y lo que escribas. Nunca filas, contraseñas, servidor ni usuario. ${others(ai)}`}>
          {ai.accepted.includes(ai.company) ? <Btn onClick={() => save({ accepted: ai.accepted.filter((c) => c !== ai.company) })}>Retirar permiso</Btn> : <span class="dim">Se pide la primera vez</span>}
        </Row>}
      </>}
    </div>
  )
}
