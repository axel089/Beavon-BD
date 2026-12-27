#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Instalador propio de Beavon: una ventana con la cara de la app que ejecuta en silencio el NSIS que lleva dentro.
mod instalar;
mod windows;

use instalar::{Avance, Fallo, Pedido, APP_EXE, APP_SIZE, VERSION};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Mutex,
    },
};
use tauri::{ipc::Channel, AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_dialog::DialogExt;

#[derive(Default)]
struct App {
    /// Tomado mientras se instala; impide dos instalaciones a la vez.
    en_marcha: Mutex<()>,
    cancelar: AtomicBool,
}

#[derive(Serialize)]
struct Estado {
    version: &'static str,
    tamano: u64,
    carpeta: PathBuf,
    /// Versión ya instalada, si la hay.
    previa: Option<String>,
    /// La instalada es más nueva que la que trae este instalador.
    mas_nueva: bool,
    escritorio: bool,
    sql: bool,
}

fn numeros(v: &str) -> Vec<u64> {
    v.split(['.', '-', '+']).map_while(|n| n.parse().ok()).collect()
}

/// Carpeta y versión de la instalación que registró el NSIS, si sigue en su sitio.
fn previa() -> Option<(PathBuf, String)> {
    #[cfg(debug_assertions)]
    if let Ok(p) = std::env::var("BEAVON_PRUEBA_PREVIA") {
        let (v, dir) = p.split_once('|')?;
        return Some((dir.into(), v.into()));
    }
    const CLAVE: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Beavon";
    let desinstalador = windows::registro(CLAVE, "UninstallString")?;
    let dir = Path::new(desinstalador.trim_matches('"')).parent()?.to_path_buf();
    // Un corte a mitad de una actualización anterior deja solo la copia apartada
    let sigue = dir.join(APP_EXE).exists() || instalar::apartada(&dir).exists();
    sigue.then(|| (dir, windows::registro(CLAVE, "DisplayVersion").unwrap_or_default()))
}

#[tauri::command]
fn estado(app: AppHandle) -> Result<Estado, String> {
    let anterior = previa();
    let en_escritorio = || app.path().desktop_dir().is_ok_and(|d| d.join("Beavon.lnk").exists());
    let con_sql = || windows::registro(r"Software\Classes\.sql", "").as_deref() == Some("Beavon.sql");
    let nueva = anterior.is_none();
    let carpeta = match &anterior {
        Some((dir, _)) => dir.clone(),
        None => local(&app)?.join("Beavon"),
    };
    Ok(Estado {
        version: VERSION,
        tamano: APP_SIZE,
        carpeta,
        mas_nueva: anterior.as_ref().is_some_and(|(_, v)| numeros(v) > numeros(VERSION)),
        previa: anterior.map(|(_, v)| v),
        escritorio: nueva || en_escritorio(),
        sql: nueva || con_sql(),
    })
}

fn local(app: &AppHandle) -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    if let Ok(p) = std::env::var("BEAVON_PRUEBA_LOCAL") {
        return Ok(p.into());
    }
    app.path().local_data_dir().map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn elegir(app: AppHandle, actual: PathBuf) -> Option<PathBuf> {
    let desde = actual.ancestors().find(|p| p.is_dir()).map(Path::to_path_buf).unwrap_or_default();
    let ventana = app.get_webview_window("main")?;
    let dir = app.dialog().file().set_parent(&ventana).set_title("Carpeta para Beavon").set_directory(desde).blocking_pick_folder()?.into_path().ok()?;
    Some(instalar::subcarpeta(dir))
}

#[tauri::command(async)]
fn instalar_app(app: State<App>, pedido: Pedido, avance: Channel<Avance>) -> Result<(), Fallo> {
    let Ok(_uno) = app.en_marcha.try_lock() else { return Err(Fallo::otro("La instalación ya está en marcha.")) };
    app.cancelar.store(false, SeqCst);
    let carpeta = previa().map(|(dir, _)| dir).unwrap_or(pedido.carpeta.clone());
    instalar::instalar(&Pedido { carpeta, ..pedido }, &app.cancelar, |a| {
        let _ = avance.send(a);
    })
}

#[tauri::command]
fn cancelar(app: State<App>) {
    app.cancelar.store(true, SeqCst)
}

#[tauri::command]
fn abierta(carpeta: PathBuf) -> bool {
    windows::en_uso(&carpeta.join(APP_EXE))
}

/// Pide a la app que se cierre, como si se pulsara su X: si hay cambios sin guardar, pregunta ella. Falso si no tiene ventana.
#[tauri::command]
fn cerrar_app(carpeta: PathBuf) -> bool {
    windows::cerrar(&carpeta.join(APP_EXE))
}

/// Windows abre los .sql con otro programa que se eligió a mano; ningún instalador puede cambiar eso.
#[tauri::command]
fn sql_de_otro() -> bool {
    windows::registro(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.sql\UserChoice", "ProgId").is_some_and(|p| p != "Beavon.sql")
}

#[tauri::command]
fn abrir(app: AppHandle, carpeta: PathBuf) -> Result<(), String> {
    Command::new(carpeta.join(APP_EXE)).current_dir(&carpeta).spawn().map_err(|e| format!("Beavon está instalado, pero no se pudo abrir: {e}"))?;
    app.exit(0);
    Ok(())
}

fn main() {
    // Sin WebView2 esta ventana no se puede mostrar; el NSIS de siempre sabe instalarlo
    if tauri::webview_version().is_err() {
        if let Err(e) = instalar::normal() {
            windows::aviso(&format!("No se pudo abrir el instalador de Beavon: {e}"));
        }
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(App::default())
        .invoke_handler(tauri::generate_handler![estado, elegir, instalar_app, cancelar, abierta, cerrar_app, sql_de_otro, abrir])
        .setup(|app| {
            // Nace oculta y la muestra la interfaz ya pintada, sin destello blanco
            let v = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
                .title("Instalar Beavon")
                .inner_size(720., 460.)
                .resizable(false)
                .maximizable(false)
                .decorations(false)
                .shadow(true)
                .center()
                // En el temporal, que Windows limpia: el instalador no debe dejar una carpeta propia en el equipo
                .data_directory(std::env::temp_dir().join("beavon-webview-instalador"))
                .visible(false);
            #[cfg(debug_assertions)]
            let v = if std::env::var_os("BEAVON_PRUEBA_LOCAL").is_some() { v.position(-5000., 0.).focused(false).focusable(false) } else { v };
            v.build()?;
            Ok(())
        })
        .on_window_event(|w, e| {
            if let WindowEvent::CloseRequested { api, .. } = e {
                let app = w.state::<App>();
                // Cerrar a media instalación es cancelarla: se deshace lo copiado y la ventana lo cuenta
                if app.en_marcha.try_lock().is_err() {
                    api.prevent_close();
                    app.cancelar.store(true, SeqCst);
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("no se pudo iniciar el instalador");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compara_versiones() {
        assert!(numeros("0.10.0") > numeros("0.9.9"));
        assert!(numeros("0.1.0") <= numeros("0.1.0"));
        assert!(numeros("") < numeros("0.1.0"));
    }
}
