// Genera el instalador de Beavon en un paso: app, NSIS de Tauri e instalador propio con el NSIS dentro.
//   node installer/build.mjs            todo, a installer/salida/
//   node installer/build.mjs --prueba   solo el instalador propio en desarrollo, con la carga que indiquen BEAVON_SETUP y BEAVON_APP
import { execFileSync } from 'node:child_process'
import { copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, rmSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join } from 'node:path'

const aqui = import.meta.dirname
const raiz = join(aqui, '..')
const prueba = process.argv.includes('--prueba')
// Nombre, autoría y derechos se escriben una sola vez, en el tauri.conf.json de la app
const { productName, mainBinaryName, bundle: { publisher, copyright } } = JSON.parse(readFileSync(join(raiz, 'tauri.conf.json'), 'utf8'))
const env = { ...process.env, BEAVON_VERSION: readFileSync(join(raiz, 'Cargo.toml'), 'utf8').match(/^version = "(.+)"/m)[1] }
const correr = (cmd, args, opts) => execFileSync(cmd, args, { stdio: 'inherit', env, cwd: aqui, ...opts })

if (prueba) {
  if (!env.BEAVON_SETUP || !env.BEAVON_APP) throw new Error('--prueba necesita BEAVON_SETUP y BEAVON_APP')
} else {
  // Un CARGO_TARGET_DIR ajeno movería los resultados de donde se buscan abajo
  delete env.CARGO_TARGET_DIR
  correr('node', [join(raiz, 'ui/node_modules/@tauri-apps/cli/tauri.js'), 'build', '--bundles', 'nsis'], { cwd: raiz })
  env.BEAVON_APP = join(raiz, `target/release/${mainBinaryName}.exe`)
  env.BEAVON_SETUP = join(raiz, `target/release/bundle/nsis/${productName}_${env.BEAVON_VERSION}_x64-setup.exe`)
}
for (const f of [env.BEAVON_APP, env.BEAVON_SETUP]) if (!existsSync(f)) throw new Error(`No existe ${f}`)

const { build } = createRequire(join(raiz, 'ui/package.json'))('esbuild')
const dist = join(aqui, 'dist')
rmSync(dist, { recursive: true, force: true })
mkdirSync(dist)
cpSync(join(aqui, 'ui/index.html'), join(dist, 'index.html'))
await build({
  entryPoints: [join(aqui, 'ui/main.jsx')],
  outdir: dist,
  bundle: true,
  minify: true,
  target: 'es2022',
  format: 'esm',
  jsx: 'automatic',
  jsxImportSource: 'preact',
  nodePaths: [join(raiz, 'ui/node_modules')],
  loader: { '.woff2': 'file', '.png': 'dataurl' },
  assetNames: 'fonts/[name]-[hash]',
  define: { CREDITO: JSON.stringify(`Desarrollado por ${publisher}. ${copyright}`) },
  logLevel: 'warning',
})

env.TAURI_CONFIG = JSON.stringify({ version: env.BEAVON_VERSION, bundle: { publisher, copyright } })
correr('cargo', ['build', '--features', 'custom-protocol', ...(prueba ? [] : ['--release'])])
if (!prueba) {
  mkdirSync(join(aqui, 'salida'), { recursive: true })
  const final = join(aqui, 'salida', `${productName}-instalador.exe`)
  copyFileSync(join(aqui, 'target/release/beavon-instalador.exe'), final)
  console.log(`\nListo: ${final}`)
}
