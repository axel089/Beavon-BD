# Design

Lenguaje visual de la aplicación de escritorio de Claude, con marca propia. Fuente de verdad: las variables al inicio de `ui/src/styles.css` y los componentes de `ui/src/ui.jsx`.

## Color
- Neutros sin tinte. Oscuro: fondo `#191919`, barras y diálogos `#1f1f1f`, menús `#303030`, botones `#3b3b3b`, campos `#2a2a2a`. Claro: `#fdfdfc`, `#f5f5f3`, `#ffffff`, `#e8e8e6`, `#f1f1ef`.
- Terracota (`--accent` `#b85733`, `--mark`): acción principal de cada vista, marca y cambios sin guardar.
- Azul (`--blue` `#257de0`, `--pick`, `--focus`): interruptores, casillas, filas seleccionadas, celda activa y foco de teclado.
- Rojo solo para lo destructivo y los errores; verde para filas nuevas, éxito y conexión abierta.
- Azul, violeta, verde y turquesa identifican MySQL, PostgreSQL, SQLite e Isar en su etiqueta.
- Texto en tres niveles (`--text`, `--text2`, `--text3`), todos con contraste de 4,5:1 o más sobre sus fondos.

## Tipografía
- Interfaz, títulos y datos: Hanken Grotesk, 14 px, cifras tabulares. SQL y tipos: JetBrains Mono. Source Serif 4 solo en el saludo de Inicio.

## Marca
- Logo elegido por Axel: el castor abrazado a la columna de la base de datos, mordiéndola, en contorno blanco sobre `#ba512e`. `icons/original.png` es su imagen; los iconos salen de ahí con las esquinas transparentes. Hasta 48 px el dibujo ocupa más del cuadro para que se distinga; `ui/src/logo.png` es esa variante.

## Disposición
- Barra superior a todo el ancho: plegar, marca, acciones y buscador. Por debajo de 1080 px las acciones quedan en icono con su nombre en el globo.
- Barra lateral: solo el árbol de conexiones, o las bases del proyecto abierto con «Todas las conexiones» encima, y, abajo, el menú Ajustes. Se pliega (Ctrl + B) y se redimensiona; doble clic en el borde recupera el ancho.
- Siempre de izquierda a derecha: Estructura y después Datos.

## Componentes
- Radios: 8 px en controles, 13 px en menús, 14 px en tarjetas, 16 px en diálogos.
- `Btn`: gris relleno sin borde. `pri` terracota, uno por vista; `dan` rojo; `ghost` sin fondo.
- `Segmented`: la pastilla se desliza; flechas para cambiar.
- `Select`: lista flotante en la capa superior, con iconos, notas, marca y búsqueda a partir de 9 opciones. `Combo`: texto libre con sugerencias.
- `Switch` para ajustes que se aplican al momento; `Check` para elegir en listas y formularios.
- `Modal`: cabecera con línea, cuerpo y pie. Se cierra pulsando fuera solo si no tiene formulario.
- Menús (`openMenu`): icono, texto y atajo a la derecha; admiten submenú (`items`), opción marcada (`check`) y `danger`.
- Exportaciones y copias: siguen en segundo plano con un anillo a la derecha de la barra superior (azul en marcha, a trazos si no se sabe el total; el dibujo del centro dice si terminó, falló o se detuvo). El detalle, en su panel (`JobsButton`). Las importaciones usan el aviso con «Detener».
- `Row`: título, descripción y control a la derecha, para ajustes.
- `Help` (o `help` en `Modal`): botón «?» junto al título de cada pantalla o diálogo con algo que explicar. Los textos están todos en `ui/src/help.js`, y salen también en Configuración, Ayuda (F1). Una función nueva lleva el suyo: qué es, cuándo sirve y qué no toca, en frases cortas y sin jerga.
- En los textos nunca se dice «la base» a secas: «base de datos» en frases y títulos, «BD» en botones cortos.
- Las tablas se abren en una sola pestaña temporal (cursiva), que se queda al editar, filtrar o con doble clic. Nunca se sustituye una con cambios sin guardar.
- Al comparar, todo lo que se puede igualar lleva casilla: objeto, cambio de estructura y fila. Estructura y Datos van en apartados con título propio, y cada cambio dice qué pasará (se agrega, se cambia, se quita). Lo que se marca de rebote se avisa.
- Los globos salen de `title`; un atajo entre paréntesis al final se muestra aparte.
- Pestañas: se ordenan arrastrando o desde su menú contextual; el punto terracota avisa de cambios sin guardar.
- Rejilla de 25, 30 o 36 px por fila (`--row` en CSS y `ROW` en `grid.jsx` deben coincidir). Fondo terracota = celda editada, verde = fila nueva, tachado = fila que se borrará.
- Tipografía azul en una celda = clave foránea; la flecha que aparece al pasar o al activarla lleva a su fila.
- Los diálogos con cambios de estructura siempre muestran el SQL.
- El árbol agrupa rutinas, triggers y eventos bajo las tablas, plegados, y solo si hay. Lo que un motor no tiene no se enseña.
- En el editor de una rutina se ve el SQL completo: «Guardar» es la confirmación, salvo en producción, donde pregunta.
- Todo lo que escribe en la base se confirma una vez, y solo una: los avisos (producción, filas sin guardar) van dentro de esa confirmación.

## Movimiento
- 120 a 220 ms y solo para cambios de estado. Lo que se cierra deja una copia inerte que se desvanece (`leave` en `ui.jsx`), sin retrasar la acción.
- Al abrir una tabla o una base de datos, la anterior sigue a la vista hasta que la nueva está lista (250 ms como mucho, `Views` en `main.jsx`). Las barras de carga solo salen a partir de 300 ms.
- Con `prefers-reduced-motion`, o con Animaciones desactivado, solo quedan los cambios de color y opacidad.
