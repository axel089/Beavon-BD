# Beavon

Gestor de bases de datos de escritorio para MySQL/MariaDB, PostgreSQL y SQLite, que también consulta archivos de Isar 3. Rust (Tauri 2 + sqlx) con interfaz en Preact.

## Compilar

Requiere Rust, Node y las Build Tools de Visual Studio.

```powershell
npm --prefix ui install
node installer/build.mjs
```

El instalador queda en `installer/salida/Beavon-instalador.exe` y la app suelta en `target/release/beavon.exe`.

## Servidores compatibles

Probado con MySQL 5.5, 5.6, 5.7 y 8.0; MariaDB 10.3 y 11.8; PostgreSQL 9.2, 9.6, 12 y 17; archivos SQLite 3. `src/compat.rs` adapta a las versiones viejas las consultas del catálogo y las tablas que genera la app. Analizar consultas requiere MySQL 5.6 o MariaDB 10.1; medirlas, MySQL 8.0.18 o MariaDB 10.1. Exportar «solo las que falten» o «sustituir repetidas» requiere PostgreSQL 9.5 o SQLite 3.24.

## Asistente

Escribe, explica y corrige SQL; nunca lo ejecuta. Funciona con Claude Code, con Codex (la cuenta de ChatGPT) o con una clave de API, y se elige en Configuración, Asistente.

Con clave: Claude, OpenAI, Gemini, DeepSeek, Kimi, MiniMax, Qwen, GLM, Grok, Mistral, Groq, OpenRouter, Together, Cohere y SiliconFlow. Kimi, MiniMax, Qwen y GLM tienen región internacional y de China: la clave de una no vale en la otra. «Otra» acepta cualquier servicio compatible con OpenAI (`https`, o `http` en este equipo), como Ollama o LM Studio en `http://localhost:11434/v1`, donde la clave es opcional. La tabla de proveedores y sus direcciones está en `src/providers.rs`.

## Probar

`cargo test` recorre SQLite. Para incluir los servidores, indica el puerto local de instancias **desechables** sin contraseña (las pruebas crean y borran bases propias, como `t_a`, `c_a`, `tr_*` y `v_vers`):

```powershell
$env:CASTORSIN_TEST_MYSQL = 33999; $env:CASTORSIN_TEST_PG = 54999; $env:CASTORSIN_TEST_MARIA = 33998; cargo test
```

Las funciones de la interfaz sin pantalla se prueban con `node format.test.mjs` y los demás `*.test.mjs`, dentro de `ui`.

Con servidores viejos: `$env:CASTORSIN_TEST_OLD = "mysql:33955,postgres:54992"; cargo test old_`.

## Atajos

| Tecla | Acción |
|---|---|
| Ctrl + K | Buscar tablas, bases y conexiones |
| Ctrl + , | Configuración |
| F1 | Ayuda |
| Ctrl + J | Mostrar u ocultar el panel de salida |
| Ctrl + O | Abrir o ejecutar un archivo SQL |
| Ctrl + B | Mostrar u ocultar la barra lateral |
| Ctrl + T / Ctrl + W | Nueva consulta / cerrar pestaña |
| Ctrl + Enter | Ejecutar la sentencia del cursor o la selección |
| Ctrl + Mayús + Enter, F9 | Ejecutar todo |
| Ctrl + Mayús + F | Buscar un texto en toda la base |
| Ctrl + F / Ctrl + H | Buscar / reemplazar en el editor |
| Mayús + Alt + F | Dar formato al SQL |
| Ctrl + S | Guardar los cambios de la tabla, del resultado o de la rutina |
| Ctrl + V | Pegar celdas copiadas de Excel |
| Ctrl + clic | Ir a la fila relacionada |
| Ctrl + Mayús + N | Nueva ventana; en la rejilla, poner NULL |
| Mayús + Enter | Abrir el valor completo de la celda |
| F5 | Actualizar la tabla |

## Dónde está cada cosa

- `src/db.rs` conexiones y ejecución; `schema.rs` catálogo; `ddl.rs` generación de SQL; `io.rs` importar y exportar; `split.rs` división de scripts; `store.rs` conexiones guardadas; `project.rs` proyectos `.beavon` (en la interfaz, `ui/src/projects.jsx`); `sqlite.rs` cambios de tabla en SQLite; `isar.rs` lectura de archivos de Isar 3, que pasa a una copia SQLite temporal de solo lectura en `isar/`, dentro de la carpeta de datos (`src/fixtures/ejemplo.isar` es su ejemplo inventado); `compare.rs` comparar e igualar bases; `versions.rs` versiones de estructura; `transfer.rs` y `translate.rs` copiar a otra base o motor (en la interfaz, el diálogo Exportar de `ui/src/transfer.jsx`, con su lista en `what.jsx`); `zip.rs` el ZIP de una exportación; `jobs.rs` exportaciones y copias en segundo plano (en la interfaz, `jobs.js` y `jobspop.jsx`); `output.rs` panel de salida; `mixed.rs` comparar motores distintos; `dialect.rs` y `dialect_prog.rs` traducir vistas, triggers y rutinas entre motores; `weight.rs` tamaño de tablas y bases de datos; `window.rs` tamaño y sitio de la ventana; `routines.rs` lectura de procedimientos, funciones y secuencias; `program.rs` crear, editar y ejecutar rutinas, triggers, eventos y vistas (`programs.jsx`); `server.rs` procesos y mantenimiento (`server.jsx`); `users.rs` usuarios y permisos (`users.jsx`); `hunt.rs` buscar en toda la base (`hunt.jsx`); `results.rs` editar resultados y parámetros `:nombre` (`sql.jsx`); `simulate.rs` y `sandbox.rs` simulaciones; `guard.rs` solo lectura y confirmaciones; `tunnel.rs` túnel SSH; `import.rs` archivos SQL; `complete.rs`, `explain.rs` y `advice.rs` ayudas del editor; `ai.rs` asistente y `providers.rs` sus proveedores con clave; `compat.rs` versiones viejas.
- `installer/` instalador propio, con su README.
- Carpeta de datos de la app: `connections.json`, `versiones/` y `copias/` (copias de seguridad automáticas).
- Varias ventanas: `src/window.rs` las abre, pasa pestañas de una a otra y rellena el menú de la barra de tareas; `ui/src/windows.js` empaqueta el estado de cada pestaña (`usePack`).
- Recorridos guiados: los textos y lo que señalan están en `ui/src/tour.js`. Si cambias el texto de un botón que señalan, cámbialo también allí.
- `ui/src/` interfaz. Los colores y tipografías están al principio de `styles.css`.
- Los archivos `.py` de la raíz son el prototipo anterior; la aplicación nueva no los usa.

## Autoría

Desarrollado por Axel Salazar. © 2026 Axel Salazar. Todos los derechos reservados. El nombre visible y el autor están en `ui/src/brand.js` y `tauri.conf.json`; el paquete de Rust y las variables `CASTORSIN_*` conservan el nombre interno.
