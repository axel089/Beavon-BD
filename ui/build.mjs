import * as esbuild from 'esbuild'
import { cpSync, mkdirSync, rmSync } from 'node:fs'

const out = process.env.OUT ?? 'dist' // cada prueba en paralelo usa la suya
rmSync(out, { recursive: true, force: true })
mkdirSync(out, { recursive: true })
cpSync('src/index.html', `${out}/index.html`)
const opts = {
  entryPoints: ['src/main.jsx'],
  outdir: out,
  bundle: true,
  minify: true,
  target: 'es2022',
  format: 'esm',
  jsx: 'automatic',
  jsxImportSource: 'preact',
  loader: { '.woff2': 'file', '.png': 'dataurl' },
  assetNames: 'fonts/[name]-[hash]',
  logLevel: 'info',
}
if (process.argv.includes('--watch')) await (await esbuild.context(opts)).watch()
else await esbuild.build(opts)
