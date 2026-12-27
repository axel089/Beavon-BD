# Graph Report - .  (2026-12-24)

## Corpus Check
- 99 files · ~210,075 words
- Verdict: corpus is large enough that graph structure adds value.

## Summary
- 1811 nodes · 6150 edges · 40 communities (39 shown, 1 thin omitted)
- Extraction: 97% EXTRACTED · 3% INFERRED · 0% AMBIGUOUS · INFERRED: 202 edges (avg confidence: 0.77)
- Token cost: 0 input · 0 output

## Community Hubs (Navigation)
- mixed.rs + ddl.rs
- db.rs + store.rs
- explain.rs + advice.rs
- main.rs + tests.rs
- simulate.rs
- io.rs + jobs.rs
- net_tests.rs + tunnel.rs
- compare.rs
- ai.rs
- transfer.rs
- instalar.rs + main.rs
- store.js + projects.jsx
- schema.rs
- versions.rs
- import.rs + db.rs
- package.json
- project.rs
- sandbox.rs + ai_falso.rs
- gui_main.py + main.py
- tauri.conf.json
- values.js + ui.jsx
- sqlite.rs
- routines.rs + README.md
- suggest.js + complete.rs
- carga.rs
- files.js + store.js
- transfer.jsx + dialogs.jsx
- output.rs
- edits.rs
- library.jsx + settings.jsx
- jobs.js + jobspop.jsx
- windows.rs
- tauri.conf.json
- README.md
- compat.rs + README.md
- editor.jsx + complete.js
- build.mjs
- build.mjs

## God Nodes (most connected - your core abstractions)
1. `Conn` - 145 edges
2. `Engine` - 125 edges
3. `TableRef` - 73 edges
4. `Column` - 49 edges
5. `toast()` - 44 edges
6. `Side` - 43 edges
7. `Config` - 41 edges
8. `Cell` - 36 edges
9. `ident()` - 36 edges
10. `ask()` - 35 edges

## Surprising Connections (you probably didn't know these)
- `AppController` --uses--> `DatabaseHandler`  [INFERRED]
  main.py → db_manager.py
- `AppController` --uses--> `UIManager`  [INFERRED]
  main.py → gui_main.py
- `reads_conditions()` --calls--> `c()`  [INFERRED]
  src/advice.rs → src/ddl.rs
- `asks_in_production()` --calls--> `yes()`  [INFERRED]
  src/guard.rs → src/schema.rs
- `old_sqlite_files()` --calls--> `create_sqlite()`  [INFERRED]
  src/old_tests.rs → src/main.rs

## Import Cycles
- 3-file cycle: `ui/src/compare.jsx -> ui/src/sidebar.jsx -> ui/src/simulate.jsx -> ui/src/compare.jsx`
- 3-file cycle: `ui/src/files.js -> ui/src/projects.jsx -> ui/src/sidebar.jsx -> ui/src/files.js`

## Communities (40 total, 1 thin omitted)

### Community 0 - "mixed.rs + ddl.rs"
Cohesion: 0.05
Nodes (112): Enums, Solo lectura y producción, Engine, as_text(), Browse, browse_sql(), c(), cell_sql() (+104 more)

### Community 1 - "db.rs + store.rs"
Cohesion: 0.05
Nodes (69): F, MutexGuard, MySqlConnection, MySqlRow, PgConnection, PgRow, Conexiones y ejecución, Sender (+61 more)

### Community 2 - "explain.rs + advice.rs"
Cohesion: 0.05
Nodes (93): Advice, advise(), aliases(), cond_of(), Conds, Ctx, finds_aliases_and_order(), Known (+85 more)

### Community 3 - "main.rs + tests.rs"
Cohesion: 0.07
Nodes (90): App, apply(), apply_ddl(), apply_rows(), auto_state(), browse(), browse_page(), cancel() (+82 more)

### Community 4 - "simulate.rs"
Cohesion: 0.09
Nodes (76): Env, Applied, apply_now(), build(), cell(), Changed, Changes, close() (+68 more)

### Community 5 - "io.rs + jobs.rs"
Cohesion: 0.06
Nodes (73): AsyncFnOnce, BufWriter, Deref, Reader, csv_line(), csv_preview(), CsvPreview, delimiter() (+65 more)

### Community 6 - "net_tests.rs + tunnel.rs"
Cohesion: 0.06
Nodes (60): AbortHandle, Auth, ChannelOpenHandle, Debug, E, Formatter, Handle, PublicKeyOrCertificate (+52 more)

### Community 7 - "compare.rs"
Cohesion: 0.12
Nodes (64): alter(), apply(), arrange(), between(), brief(), by_dependency(), c_name(), copy() (+56 more)

### Community 8 - "ai.rs"
Cohesion: 0.09
Nodes (64): Default, ai_ask(), ai_cancel(), ai_install(), ai_key(), ai_preview(), ai_save(), ai_settings() (+56 more)

### Community 9 - "transfer.rs"
Cohesion: 0.10
Nodes (63): From, Action, admin(), again(), all(), between_engines(), Build, carry() (+55 more)

### Community 10 - "instalar.rs + main.rs"
Cohesion: 0.08
Nodes (49): Child, ExitStatus, apartada(), Avance, ejecutar(), Fallo, instalar(), largo() (+41 more)

### Community 11 - "store.js + projects.jsx"
Cohesion: 0.11
Nodes (47): EnvBar(), ENVS, EnvTag(), marked(), SHORT, Home(), addBases(), Base() (+39 more)

### Community 12 - "schema.rs"
Cohesion: 0.17
Nodes (53): all_columns(), Column, column_check(), columns(), columns_in(), columns_of(), columns_sql(), databases() (+45 more)

### Community 13 - "versions.rs"
Cohesion: 0.14
Nodes (54): Only, all(), auto(), before(), between_versions(), Brief, changes(), count() (+46 more)

### Community 14 - "import.rs + db.rs"
Cohesion: 0.12
Nodes (28): Halt, lost(), Charset, connect_to(), database(), Decoder, Enc, Info (+20 more)

### Community 15 - "package.json"
Cohesion: 0.05
Nodes (42): codemirror, @codemirror/autocomplete, @codemirror/commands, @codemirror/lang-sql, @codemirror/language, @codemirror/state, @codemirror/view, esbuild (+34 more)

### Community 16 - "project.rs"
Cohesion: 0.17
Nodes (36): acceso_directo(), conn(), Found, ida_y_vuelta_sin_secretos(), is_file(), Item, Known, known_file() (+28 more)

### Community 17 - "sandbox.rs + ai_falso.rs"
Cohesion: 0.17
Nodes (22): main(), all(), close(), Env, fold(), has(), Kind, kw() (+14 more)

### Community 18 - "gui_main.py + main.py"
Cohesion: 0.06
Nodes (9): DatabaseHandler, Elimina una lista de bases de datos.         Devuelve una tupla (succeeded_list, LoginWindow, Devuelve una lista con los nombres de las BD seleccionadas., Muestra un diálogo de confirmación y devuelve True (Sí) o False (No)., UIManager, AppController, Maneja la lógica para eliminar las bases de datos seleccionadas. (+1 more)

### Community 19 - "tauri.conf.json"
Cohesion: 0.05
Nodes (39): icons/128x128.png, icons/32x32.png, icons/icon.icns, nsis, Spanish, app, security, windows (+31 more)

### Community 20 - "values.js + ui.jsx"
Cohesion: 0.15
Nodes (21): Versiones de estructura, table(), FileField(), Grid(), ROW, Value(), patchTab(), Btn() (+13 more)

### Community 21 - "sqlite.rs"
Cohesion: 0.20
Nodes (34): after_ref(), amend(), Body, canon(), clauses(), column_name(), edit(), edits_keep_the_rest() (+26 more)

### Community 22 - "routines.rs + README.md"
Cohesion: 0.14
Nodes (27): Rutinas y secuencias, all(), between(), Found, grants(), list(), my_tour(), mysql() (+19 more)

### Community 23 - "suggest.js + complete.rs"
Cohesion: 0.10
Nodes (32): Ayudas del editor SQL, Catalog, catalog_of_each_engine(), check(), completions(), Fk, hides_only_the_secret_statement(), redact() (+24 more)

### Community 24 - "carga.rs"
Cohesion: 0.10
Nodes (28): AtomicUsize, OwnedReadHalf, OwnedWriteHalf, archivos(), cfg(), copiar(), cortes(), dir() (+20 more)

### Community 25 - "files.js + store.js"
Cohesion: 0.17
Nodes (28): Asistente de IA, permit(), save(), isAuto(), resetAuto(), clean(), exportData(), exportQuery() (+20 more)

### Community 26 - "transfer.jsx + dialogs.jsx"
Cohesion: 0.10
Nodes (20): AutoDialog(), Dialog(), FkDialog(), IndexDialog(), SimulateDialog(), dismiss(), label(), long() (+12 more)

### Community 27 - "output.rs"
Cohesion: 0.18
Nodes (19): clip(), deliver(), Entry, folds_bulk_writes(), Log, mine(), push(), Arc (+11 more)

### Community 28 - "edits.rs"
Cohesion: 0.27
Nodes (22): Auto, ceiling(), edits_mysql(), edits_postgres(), edits_sqlite(), fails(), first(), index() (+14 more)

### Community 29 - "library.jsx + settings.jsx"
Cohesion: 0.19
Nodes (19): addFavorite(), cleanSaved(), FavoriteDialog(), keep(), remember(), saveFavorites(), twin(), Data() (+11 more)

### Community 30 - "jobs.js + jobspop.jsx"
Cohesion: 0.22
Nodes (18): alive(), background(), confirmJobs(), forget(), jobs, joint(), pct(), running() (+10 more)

### Community 31 - "windows.rs"
Cohesion: 0.13
Nodes (18): AsRef, HWND, aviso(), Busca, cerrar(), en_uso(), libre(), registro() (+10 more)

### Community 32 - "tauri.conf.json"
Cohesion: 0.12
Nodes (15): app, security, windows, build, frontendDist, bundle, active, icon (+7 more)

### Community 33 - "README.md"
Cohesion: 0.14
Nodes (14): Beavon (README), Catálogo de objetos, Simulaciones, Túnel SSH, Instalador propio, Diagrama editable, Rejilla de datos, Cambios de estructura (+6 more)

### Community 34 - "compat.rs + README.md"
Cohesion: 0.28
Nodes (11): Cow, Servidores viejos, closing(), code_at(), ddl(), mysql(), query(), rewrites() (+3 more)

### Community 35 - "editor.jsx + complete.js"
Cohesion: 0.26
Nodes (11): catalog(), seen, colors, dialects, Editor(), engineWords(), lang(), source() (+3 more)

### Community 36 - "build.mjs"
Cohesion: 0.25
Nodes (6): { build }, dist, env, { productName, mainBinaryName, bundle: { publisher, copyright } }, prueba, raiz

## Knowledge Gaps
- **96 isolated node(s):** `raiz`, `prueba`, `{ productName, mainBinaryName, bundle: { publisher, copyright } }`, `env`, `{ build }` (+91 more)
  These have ≤1 connection - possible missing edges or undocumented components.
- **1 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `Engine` connect `mixed.rs + ddl.rs` to `db.rs + store.rs`, `explain.rs + advice.rs`, `main.rs + tests.rs`, `simulate.rs`, `io.rs + jobs.rs`, `net_tests.rs + tunnel.rs`, `compare.rs`, `ai.rs`, `transfer.rs`, `schema.rs`, `versions.rs`, `import.rs + db.rs`, `project.rs`, `sandbox.rs + ai_falso.rs`, `routines.rs + README.md`, `suggest.js + complete.rs`, `carga.rs`, `edits.rs`, `compat.rs + README.md`?**
  _High betweenness centrality (0.174) - this node is a cross-community bridge._
- **Why does `Conn` connect `db.rs + store.rs` to `mixed.rs + ddl.rs`, `explain.rs + advice.rs`, `main.rs + tests.rs`, `simulate.rs`, `io.rs + jobs.rs`, `net_tests.rs + tunnel.rs`, `compare.rs`, `transfer.rs`, `schema.rs`, `versions.rs`, `import.rs + db.rs`, `sandbox.rs + ai_falso.rs`, `sqlite.rs`, `routines.rs + README.md`, `suggest.js + complete.rs`, `carga.rs`, `output.rs`, `edits.rs`?**
  _High betweenness centrality (0.169) - this node is a cross-community bridge._
- **Why does `Beavon (README)` connect `README.md` to `mixed.rs + ddl.rs`, `db.rs + store.rs`, `compat.rs + README.md`, `values.js + ui.jsx`, `routines.rs + README.md`, `suggest.js + complete.rs`, `files.js + store.js`?**
  _High betweenness centrality (0.126) - this node is a cross-community bridge._
- **What connects `Elimina una lista de bases de datos.         Devuelve una tupla (succeeded_list`, `Devuelve una lista con los nombres de las BD seleccionadas.`, `Muestra un diálogo de confirmación y devuelve True (Sí) o False (No).` to the rest of the system?**
  _101 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `mixed.rs + ddl.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.05 - nodes in this community are weakly interconnected._
- **Should `db.rs + store.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.05247376311844078 - nodes in this community are weakly interconnected._
- **Should `explain.rs + advice.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.052650494159928125 - nodes in this community are weakly interconnected._