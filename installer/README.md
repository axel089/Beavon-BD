# Instalador de Beavon

Ventana propia que lleva dentro el instalador NSIS de Tauri y lo ejecuta en silencio. NSIS sigue encargándose del registro, los accesos directos, los `.sql` y `.beavon`, la actualización y la desinstalación.

```
node installer/build.mjs
```

Compila la app, su NSIS y este instalador, y deja `installer/salida/Beavon-instalador.exe`. **Solo cuando Axel lo autorice.**

- `src/instalar.rs`: ejecución, progreso medido en disco, cancelar y volver a la versión anterior si algo falla.
- `src/windows.rs`: registro, espacio libre, app abierta.
- `ui/`: la ventana; reutiliza `ui/src/styles.css` y `ui/src/ui.jsx`.
- `nsis/`: ganchos (`/ESCRITORIO=0`, `/ABRIRSQL=0`), imágenes e icono del desinstalador; los usa `tauri.conf.json` de la app.
- Nombre, autoría y derechos salen de `tauri.conf.json` de la app; la versión, de su `Cargo.toml`.

Para probar sin instalar nada: `node installer/build.mjs --prueba` con `BEAVON_SETUP` (un NSIS de mentira) y `BEAVON_APP` (el ejecutable que copia). En desarrollo, `BEAVON_PRUEBA_LOCAL`, `BEAVON_PRUEBA_PREVIA` (`versión|carpeta`) y `BEAVON_PRUEBA_LIBRE` simulan carpeta base, versión instalada y espacio libre.
