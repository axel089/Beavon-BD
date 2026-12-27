/**
 * Recorridos guiados: señalan cada parte de una pantalla y cuentan para qué sirve.
 * Paso: [dónde, título, texto, extra]. Dónde: selector CSS y, tras «|», el texto con el que empieza; varios se prueban en orden.
 * Si no está en pantalla, el paso sale en el centro. Extra: `opt` lo salta si no está; `code` y `rows` enseñan un ejemplo si no está; `click` pulsa algo antes (solo cambia de vista, nunca toca datos).
 */
import { S, compareWith, conn, current, newSql, openTab, openTable, persist, set, toast } from './store.js'
import { exportData } from './files.js'
import { simulateWith } from './simulate.jsx'
import { huntIn } from './hunt.jsx'

const opt = { opt: true }
export const TOURS = {
  home: { name: 'Primeros pasos', go: () => set({ active: null, side: true, project: null }), steps: [
    [null, 'Bienvenido a Beavon', 'Una base de datos guarda información en tablas, como hojas de cálculo relacionadas entre sí. Beavon te deja verlas, cambiarlas y hacerles preguntas.'],
    [['.home .btn|Nueva conexión'], 'Empieza por una conexión', 'Son los datos para entrar en un servidor MySQL o PostgreSQL, o un archivo SQLite o Isar. Se escriben una vez y quedan guardados.'],
    [['.side'], 'Tus bases de datos', 'Al conectar, aquí aparecen las bases de datos y, dentro, sus tablas. Pulsa para abrir. El clic derecho enseña todo lo que puedes hacer con cada una.'],
    [['.side .finds', '.side-find'], 'Encuentra lo que buscas', 'Un filtro es para las bases de datos y el otro para las tablas. Con punto y coma ves varias a la vez: «users; pedidos».', opt],
    [['.topbar .acts'], 'Las herramientas', 'Desde aquí abres una consulta, importas un archivo SQL, comparas dos bases de datos o ensayas un cambio en una copia.'],
    [['.pjs'], 'Proyectos', 'Juntan en un solo sitio las bases de datos de un mismo trabajo. No hacen falta para empezar.', opt],
    [null, 'Si te pierdes', 'Los botones «?» explican cada pantalla. Todos los recorridos están en Configuración, Ayuda, o pulsando F1.'],
  ] },
  db: { name: 'La ficha de una base de datos', go: (id, db) => openTab({ kind: 'db', conn: id, db }), steps: [
    [['.dbview table.rows', '.dbview .idle'], 'Sus tablas', 'Cada línea es una tabla, con las filas que tiene y lo que ocupa. Pulsa una para abrirla.'],
    [['.dbview header .btn|Diagrama'], 'Verla dibujada', 'El diagrama enseña las tablas y las líneas que las unen. Es la forma más rápida de entender una base de datos que no conoces.'],
    [['.dbview header .btn|Consulta'], 'Hacerle preguntas', 'Abre el editor de SQL. Si no sabes SQL, puedes pedirlo con tus palabras.'],
    [['.dbview header .btn|Versiones'], 'Volver atrás', 'Beavon guarda cómo están hechas las tablas antes de cada cambio que haces desde aquí.'],
    [['.dbview .tools .btn|Exportar'], 'Sacar una copia', 'Guárdala en un archivo o pásala a otro servidor. Hazlo antes de un cambio importante.'],
    [['.dbview .tools .btn|Buscar en la BD'], 'Buscar en todas partes', '¿No sabes en qué tabla está un dato? Escríbelo y se busca en todas.'],
  ] },
  table: { name: 'Una tabla: estructura y datos', go: openFirst, steps: [
    [['.modes > .seg'], 'Dos caras de la misma tabla', '«Estructura» es cómo está hecha: qué campos tiene. «Datos» son las filas que guarda.'],
    [['.seg [role=radio]|Columnas'], 'Columnas', 'Son los campos. El tipo dice qué cabe en cada uno: números, texto, fechas. La llave marca el campo que distingue una fila de otra.', { ...opt, click: '.modes > .seg button|Estructura' }],
    [['.seg [role=radio]|Índices'], 'Índices', 'Como el índice de un libro: ayudan a encontrar filas rápido. Convienen en los campos por los que buscas a menudo.', opt],
    [['.seg [role=radio]|Claves foráneas'], 'Claves foráneas', 'Unen esta tabla con otra. Por ejemplo, cada pedido apunta a su cliente, y no se puede poner un cliente que no existe.', opt],
    [['.gridwrap', '.grid'], 'Cambiar datos', 'Haz doble clic en una celda para cambiarla. Queda marcada en color, y la base de datos no cambia hasta que pulsas «Guardar cambios».', { click: '.modes > .seg button|Datos' }],
    [['.bar .btn|Filtrar'], 'Ver solo lo que importa', 'Elige un campo, una comparación y un valor. El clic derecho en una celda también filtra por ese valor.'],
    [['.bar .btn|Fila'], 'Añadir filas', 'Añade una fila vacía para rellenarla. También puedes copiar celdas en Excel y pegarlas aquí con Ctrl + V.'],
  ] },
  sql: { name: 'Consultas', go: (id, db) => newSql(id, db), steps: [
    [['.composer .cm-content', '.composer'], 'Aquí se escribe SQL', 'SQL es el idioma para hablar con una base de datos. Para ver una tabla: SELECT * FROM clientes. Al escribir, se proponen los nombres.'],
    [['.composer .chip'], 'Mira dónde estás', 'La consulta se ejecuta en esta base de datos. Compruébalo antes de cambiar algo.'],
    [['.cfoot .btn|Ejecutar'], 'Ejecutar', 'Ejecuta la sentencia donde está el cursor, o lo que tengas seleccionado. «Todo» ejecuta el texto entero.'],
    [['.tabbody.sql .out'], 'El resultado', 'Las filas salen aquí. Si se ve la clave de la tabla, puedes cambiar sus celdas con doble clic.'],
    [['.cfoot .btn|Analizar'], '¿Va lenta?', '«Analizar» dice por qué, con palabras, y qué índice ayudaría. No cambia nada.'],
    [['.cfoot .btn|Simular'], 'Ensaya antes de cambiar', 'UPDATE cambia filas y DELETE las borra. Pruébalos en una copia con «Simular» y mira qué pasaría.', opt],
    [['.cfoot [aria-label^="Historial"]'], 'No se pierde nada', 'Aquí están las consultas que ya ejecutaste. Con la estrella guardas las que más usas.'],
  ] },
  ai: { name: 'Asistente', go: (id, db) => newSql(id, db), steps: [
    [['.ai-ask input'], 'Pídelo con tus palabras', 'Por ejemplo: «los diez clientes que más compraron este año». El asistente escribe el SQL por ti.'],
    [['.ai-ask .btn|Ver qué se envía'], 'Qué sale de tu equipo', 'Se envían tu petición y los nombres de tablas y campos, no las filas. Aquí puedes leerlo antes.'],
    [['.ai-ask .btn|Pedir'], 'Nunca ejecuta nada', 'Te enseña una propuesta. Tú decides si la pones en el editor, la revisas y la ejecutas.'],
    [['.ai-ask .btn|Explicar'], 'Para aprender', 'Explica con palabras el SQL que tengas en el editor o la parte que selecciones.'],
    [null, 'Antes de usarlo', 'Hace falta una cuenta de Claude o de ChatGPT, una clave de API (Claude, OpenAI, Gemini, DeepSeek, Kimi y otros) o un servicio compatible con OpenAI, como Ollama. Se elige en Configuración, Asistente.'],
  ] },
  simulate: { name: 'Simulaciones', edits: true, go: (id, db) => simulateWith(id, db), steps: [
    [null, 'Un ensayo sin riesgo', 'Beavon hace una copia temporal de la base de datos. Pruebas ahí lo que quieras y ves qué cambiaría. La de verdad no se toca.'],
    [['.simnew .pick'], 'Elige qué copiar', 'Toda la base de datos es lo más fiel. Si es muy grande, copia solo algunas tablas. Una muestra sirve para probar, pero no se podrá aplicar.', opt],
    [['.simnew .go .btn'], 'Crea la copia', 'Al terminar se abre un editor que solo trabaja en ella.', opt],
    [['.simbar + * + .composer', '.composer'], 'Escribe el cambio', 'En la copia escribes el UPDATE o el DELETE, o se lo pides al asistente, y pulsas «Probar».', { code: 'UPDATE productos\nSET precio = precio * 1.1\nWHERE categoria = \'Bebidas\'' }],
    [['.simtools'], 'Mira qué cambió', 'Verás cada tabla con sus filas nuevas, cambiadas y borradas. Ábrela para comparar cómo queda y cómo está ahora.', { rows: [['productos', 'change', '24 modificadas'], ['avisos', 'add', '1 nueva'], ['carritos', 'drop', '3 eliminadas']] }],
    [['.simbar .btn|Aplicar'], 'Decide', 'Si te convence, «Aplicar a la BD real» hace lo mismo en la de verdad, con una copia de seguridad antes. Si no, descártala.'],
  ] },
  compare: { name: 'Comparar bases de datos', go: (id, db) => compareWith(id, db), steps: [
    [null, 'Encuentra las diferencias', 'Compara dos bases de datos, en sus tablas y en sus filas. Sirve, por ejemplo, para pasar a producción lo que hiciste en pruebas.'],
    [['.versus > :first-child'], 'El origen', 'Es la que está bien: cómo debe quedar la otra. Nunca se modifica.'],
    [['.versus > :nth-child(3)'], 'El destino', 'Es la que cambiaría. Mira bien cuál es: si las pusiste al revés, el botón de las flechas las intercambia.'],
    [['.versus > .btn|Comparar'], 'Compara', 'Solo lee, así que puedes hacerlo sin miedo.'],
    [['table.cmpt'], 'Elige qué pasar', 'Saldrá una lista con lo que falta, sobra o es distinto. Marca lo que quieras; al abrir una tabla eliges campo por campo y fila por fila.', { rows: [['clientes', 'change', '2 diferencias'], ['cupones', 'add', 'Falta en el destino'], ['pruebas', 'drop', 'Sobra en el destino']] }],
    [['.status.sync .go .btn.pri'], 'Iguala', '«Igualar lo marcado» cambia el destino. Antes te dice qué va a hacer y pide que lo confirmes. Lo que no marques no se toca.'],
  ] },
  versions: { name: 'Versiones', go: (id, db) => openTab({ kind: 'versions', conn: id, db }), steps: [
    [null, 'La historia de tus tablas', 'Una versión recuerda cómo están hechas las tablas: campos, índices y relaciones. No guarda las filas; para eso usa «Exportar».'],
    [['.vside ol', '.idle .btn|Guardar'], 'Las versiones guardadas', 'Beavon guarda una sola antes de cada cambio de estructura que haces desde aquí. Pulsa una para ver qué ha cambiado desde entonces.'],
    [['.vside header .btn|Guardar', '.idle .btn|Guardar'], 'Guarda la tuya', 'Ponle un nombre antes de algo importante, como «Antes de cambiar pedidos».'],
    [['.vbar'], 'Compara dos momentos', 'Elige desde cuál y hasta cuál. Lo normal es comparar una versión con el estado actual.'],
    [['.vbody'], 'Qué cambió', 'Cada tabla distinta sale aquí. Ábrela para ver cómo era y cómo es.', { rows: [['pedidos', 'change', '1 diferencia'], ['cupones', 'add', 'Añadido']] }],
    [['.vtools .btn|Restaurar'], 'Volver atrás', 'Deja la estructura como estaba. Un campo que se añadió después se quita con sus datos; antes de aceptar te avisa de lo que se perdería.'],
  ] },
  export: { name: 'Exportar o copiar', go: (id, db) => exportData(id, db), steps: [
    [['.tf > :first-child'], 'Qué se exporta', 'Marca las bases de datos o las tablas que quieras llevarte.'],
    [['.tf > :last-child .seg'], 'A dónde', 'SQL sirve de copia de seguridad. CSV se abre con Excel. JSON es para programas. También puedes copiar directamente a otra base de datos, incluso de otro motor.'],
    [['.tf [role=group][aria-label=Tablas]', '.tf .field|Tablas'], 'Las tablas', '«Crearlas» incluye en el archivo cómo están hechas. «Borrarlas antes» quita las que haya al importarlo, con sus datos: márcalo solo si quieres sustituirlas.', opt],
    [['.tf .field|Datos'], 'Los datos', 'Decide qué pasa donde esas filas ya existan. «Insertar solo las que falten» respeta las que hay.', opt],
    [['.foot .btn.pri'], 'Guarda', 'Sigue en segundo plano mientras haces otra cosa. El anillo de arriba a la derecha enseña cuánto falta.'],
    [null, 'Para recuperarla', 'Un archivo SQL se vuelve a cargar con «Archivo SQL», en la ficha de la base de datos. Prueba primero en una nueva.'],
  ] },
  diagram: { name: 'Diagrama', go: (id, db) => openTab({ kind: 'diagram', conn: id, db }), steps: [
    [['.canvas'], 'Tu base de datos, dibujada', 'Cada caja es una tabla y cada línea une dos tablas relacionadas. Arrastra el fondo para moverte y las cajas para ordenarlas: eso solo cambia el dibujo.'],
    [['.umlbar'], 'Acercar y alejar', 'También con la rueda del ratón. «Ver todo» encaja el dibujo en la ventana.'],
    [['.bar .btn|Ordenar'], 'Ponlo en orden', 'Coloca las tablas relacionadas cerca unas de otras. Se puede deshacer.'],
    [['.bar .btn|Nueva tabla'], 'También se diseña', 'Crea tablas aquí mismo. Para relacionarlas, arrastra el punto de un campo hasta otra tabla. Antes de cambiar algo verás el SQL.', opt],
  ] },
  program: { name: 'Vistas, procedimientos, funciones y triggers', edits: true, go: (id, db) => openTab({ kind: 'db', conn: id, db }), steps: [
    [null, 'SQL que vive en la base de datos', 'Además de tablas, una base de datos guarda SQL con nombre, para no escribirlo cada vez.'],
    [null, 'Cuál es cuál', 'Una vista es una consulta que se abre como una tabla. Una función calcula algo. Un procedimiento hace varios pasos cuando lo pides. Un trigger actúa solo al cambiar una fila.'],
    [['.dbview header .btn|Nuevo'], 'Crear', 'Elige qué quieres y ponle nombre. Empiezas con una plantilla que ya funciona, no con la hoja en blanco.', opt],
    [['.pcode'], 'El código', 'Cambia la plantilla por lo tuyo. Si algo está mal, el error sale encima y no se pierde lo escrito.', { code: 'CREATE FUNCTION con_iva(precio DECIMAL(10,2))\n  …\n  RETURN precio * 1.16;' }],
    [['.bar .btn.pri|Guardar', '.bar .btn.pri|Crear'], 'Guardar y probar', 'Guarda el código en la base de datos. Las funciones y los procedimientos tienen además «Ejecutar», que te pide los valores.'],
  ] },
  hunt: { name: 'Buscar en toda la base de datos', go: (id, db) => huntIn(id, db), steps: [
    [['.hunt .search'], 'Escribe lo que buscas', 'Un nombre, un correo, un número. Se busca en todas las tablas, aunque no sepas en cuál está.'],
    [['.hunt .tools .btn'], 'Busca', 'Lo encontrado va saliendo debajo. Pulsa un resultado para abrir esa fila en su tabla. Si tarda mucho, puedes detenerlo.'],
  ] },
  procs: { name: 'Procesos del servidor', server: true, go: (id) => openTab({ kind: 'procs', conn: id }), steps: [
    [['.dbview header h1'], 'Qué hace el servidor ahora', 'Míralo cuando algo va lento o se queda colgado.'],
    [['table.procs', '.dbview .idle'], 'Quién hace esperar', '«Bloquea a» marca al que tiene parados a los demás. En su menú puedes detener su consulta o cerrar su conexión, que deshace lo que no haya confirmado.'],
    [['.inner-sw|Actualizar solo'], 'En vivo', 'Déjalo encendido para verlo cambiar mientras miras.'],
  ] },
  users: { name: 'Usuarios y permisos', server: true, go: (id) => openTab({ kind: 'users', conn: id }), steps: [
    [['.users aside'], 'Quién puede entrar', 'Son los usuarios de este servidor, no los de tu programa. Pulsa uno para ver qué puede hacer.'],
    [['.users table.lv', '.users .adm'], 'Qué puede hacer', 'En cada base de datos: nada, solo leer, leer y escribir, o control total. Un administrador puede con todo.'],
    [['.users [aria-label="Nuevo usuario"]'], 'Uno para cada programa', 'Crea un usuario distinto para cada programa, con el permiso más bajo que le baste. Así un fallo hace menos daño.'],
  ] },
}
function openFirst(id, db) {
  const t = S.open[id].objects[db]?.find((o) => !o.view)
  t ? openTable(id, db, t) : toast('Esta base de datos no tiene tablas todavía. Crea una y vuelve a abrir el recorrido.')
}

const root = () => [...document.querySelectorAll('dialog[open]:not(.tour, .leaving)')].at(-1) ?? document
/** Lo que señala un paso, si se ve. */
export function find(at) {
  for (const s of [at ?? []].flat()) {
    const [css, text] = s.split('|')
    const el = [...root().querySelectorAll(css)].find((e) => (!text || e.textContent.trim().startsWith(text)) && e.getClientRects().length && !e.closest('[hidden], [inert]'))
    if (el) return el
  }
}

/** Empieza un recorrido en la pantalla actual o, con `open`, abre antes la suya. */
export async function startTour(id, open) {
  const t = TOURS[id], cur = current()
  if (open) {
    const fits = (x) => S.open[x] && !(t.server && conn(x).engine === 'sqlite') && !(t.edits && conn(x).isar)
    const c = fits(cur?.conn) ? cur.conn : Object.keys(S.open).find(fits)
    if (id !== 'home' && !c) return toast(Object.keys(S.open).length ? 'Este recorrido necesita una conexión de MySQL o PostgreSQL. Ábrela y vuelve a intentarlo.' : 'Conecta antes con una base de datos y vuelve a abrir el recorrido.')
    const o = S.open[c], db = cur?.conn === c && cur.db || Object.keys(o?.expanded ?? {}).find((d) => o.expanded[d]) || (o?.dbs.includes(conn(c)?.database) ? conn(c).database : o?.dbs[0])
    t.go(c, db)
    const first = t.steps.find((s) => s[0] && !s[3]?.opt)[0]
    for (let i = 0; i < 40 && !find(first); i++) await new Promise((r) => setTimeout(r, 100))
    if (!find(first) && t.steps[0][0]) return
  }
  const c = t.steps.find((s) => s[3]?.click)
  if (c) { find(c[3].click)?.click(); await new Promise((r) => setTimeout(r, 60)) } // sin esto parecería que faltan pasos
  offered(id)
  set({ tour: id })
}

const seen = () => JSON.parse(localStorage.getItem('tours') ?? '[]')
const offered = (id) => { if (!seen().includes(id)) persist('tours', [...seen(), id]) }
const AT = { db: 'db', table: 'table', sql: 'sql', simulate: 'simulate', compare: 'compare', versions: 'versions', diagram: 'diagram', program: 'program', hunt: 'hunt', procs: 'procs', users: 'users' }
/** La primera vez que se entra en una pantalla ofrece su recorrido, sin interrumpir. */
export function offer(kind) {
  const id = kind ? AT[kind] : S.conns.length ? null : 'home'
  if (!id || !S.prefs.tours || S.tour || S.dialog || seen().includes(id)) return
  offered(id)
  const now = { id: `tour:${id}`, tour: id, kind: 'info', text: `¿Primera vez aquí? «${TOURS[id].name}», explicado paso a paso.`, act: ['Ver recorrido', () => startTour(id)] }
  set({ toasts: [...S.toasts.filter((t) => !t.tour), now] })
}
