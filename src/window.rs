//! Las ventanas: su tamaño y su sitio, abrir otras y pasar pestañas de una a otra.
use crate::{db::Res, store, App};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::PathBuf, sync::Mutex, time::Duration};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use tokio::sync::oneshot;

/// Todas las ventanas son del mismo proceso: comparten las conexiones abiertas, y una pestaña que cambia de ventana conserva la suya.
#[derive(Default)]
pub struct Windows {
    /// La última que se usó: ahí se abren los archivos que llegan de Windows.
    last: Mutex<String>,
    /// Pestañas que esperan a que una ventana las recoja: ventana, pestaña y contenido.
    parcels: Mutex<Vec<(String, String, String)>>,
    /// Quien espera saber si se recogió cada una.
    waiting: Mutex<HashMap<String, oneshot::Sender<()>>>,
}

fn last(app: &AppHandle) -> Option<WebviewWindow> {
    let l = app.state::<Windows>().last.lock().unwrap().clone();
    app.get_webview_window(&l).or_else(|| app.webview_windows().into_values().next())
}

/// Avisa a la última ventana usada de que hay archivos por abrir, y la trae al frente.
pub fn files(app: &AppHandle) {
    if let Some(w) = last(app) {
        let _ = app.emit_to(w.label(), "open-file", ());
        front(&w);
    }
}

fn front(w: &WebviewWindow) {
    let _ = w.unminimize();
    let _ = w.set_focus();
}

/// Abre otra ventana, junto a la última o donde diga `at`. No llamar desde el hilo de los eventos: en Windows se bloquearía.
pub fn open(app: &AppHandle, label: Option<String>, at: Option<(i32, i32)>) -> Res<String> {
    let near = || last(app)?.outer_position().ok().map(|p| (p.x + 32, p.y + 32));
    let at = at.or_else(near);
    let mut c = app.config().app.windows[0].clone();
    c.label = label.unwrap_or_else(|| format!("w-{}", uuid::Uuid::new_v4()));
    let w = WebviewWindowBuilder::from_config(app, &c).and_then(|b| b.build()).map_err(|e| format!("No se pudo abrir la ventana: {e}"))?;
    remember(&w, app.state::<App>().file.with_file_name("ventana.json"), at);
    Ok(c.label)
}

/// `label`: para volver a abrir una que quedó de la última vez, con lo que tenía.
#[tauri::command]
pub async fn new_window(app: AppHandle, label: Option<String>) -> Res<()> {
    let label = label.filter(|l| l.strip_prefix("w-").is_some_and(|u| uuid::Uuid::parse_str(u).is_ok()));
    if label.as_ref().is_some_and(|l| app.get_webview_window(l).is_some()) {
        return Ok(());
    }
    open(&app, label, None).map(|_| ())
}

/// Pasa una pestaña a la ventana de Beavon que haya bajo el puntero o, si no hay, a una nueva. Falso si se soltó en la suya.
/// Vuelve cuando la otra ventana ya la tiene: hasta entonces, quien la envía no la suelta.
#[tauri::command]
pub async fn move_tab(app: AppHandle, win: WebviewWindow, w: State<'_, Windows>, id: String, tab: String, drag: bool) -> Res<bool> {
    let point = if drag { app.cursor_position().ok().map(|p| (p.x as i32, p.y as i32)) } else { None };
    let to = point.and_then(|p| under(&app, p));
    if to.as_ref().is_some_and(|t| t.label() == win.label()) {
        return Ok(false);
    }
    let label = to.as_ref().map_or_else(|| format!("w-{}", uuid::Uuid::new_v4()), |t| t.label().into());
    let (tx, rx) = oneshot::channel();
    w.waiting.lock().unwrap().insert(id.clone(), tx);
    w.parcels.lock().unwrap().push((label.clone(), id.clone(), tab));
    let sent = match &to {
        Some(t) => {
            front(t);
            app.emit_to(&label, "tabs", ()).map_err(|e| e.to_string())
        }
        // El puntero queda sobre las pestañas de la ventana nueva
        None => {
            let s = win.scale_factor().unwrap_or(1.0);
            open(&app, Some(label), point.map(|(x, y)| (x - (380.0 * s) as i32, y - (90.0 * s) as i32))).map(|_| ())
        }
    };
    let ok = match sent {
        Ok(()) => tokio::time::timeout(Duration::from_secs(30), rx).await.is_ok_and(|r| r.is_ok()),
        Err(e) => {
            drop_parcel(&w, &id);
            return Err(e);
        }
    };
    drop_parcel(&w, &id);
    if ok { Ok(true) } else { Err("La otra ventana no pudo abrirla.".into()) }
}

fn drop_parcel(w: &Windows, id: &str) {
    w.waiting.lock().unwrap().remove(id);
    w.parcels.lock().unwrap().retain(|p| p.1 != id);
}

/// Las pestañas que esperan a esta ventana.
#[tauri::command]
pub fn take_tabs(win: WebviewWindow, w: State<'_, Windows>) -> Vec<String> {
    let mut all = w.parcels.lock().unwrap();
    let (mine, rest) = std::mem::take(&mut *all).into_iter().partition(|p| p.0 == win.label());
    *all = rest;
    mine.into_iter().map(|p: (String, String, String)| p.2).collect()
}

/// La ventana puede quedarse la pestaña. Con `ok` falso, o si ya nadie espera, se queda donde estaba.
#[tauri::command]
pub fn tab_taken(w: State<'_, Windows>, id: String, ok: bool) -> bool {
    w.waiting.lock().unwrap().remove(&id).is_some_and(|tx| ok && tx.send(()).is_ok())
}

/// La ventana de Beavon que se ve en ese punto de la pantalla, si no la tapa otro programa.
#[cfg(windows)]
fn under(app: &AppHandle, (x, y): (i32, i32)) -> Option<WebviewWindow> {
    use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::{GetAncestor, WindowFromPoint, GA_ROOT}};
    let top = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) }.0 as isize;
    app.webview_windows().into_values().find(|w| w.hwnd().is_ok_and(|h| h.0 as isize == top))
}
#[cfg(not(windows))]
fn under(app: &AppHandle, (x, y): (i32, i32)) -> Option<WebviewWindow> {
    app.webview_windows().into_values().find(|w| {
        let (Ok(p), Ok(s)) = (w.outer_position(), w.outer_size()) else { return false };
        x >= p.x && x < p.x + s.width as i32 && y >= p.y && y < p.y + s.height as i32
    })
}

/// Argumento con el que la barra de tareas pide otra ventana.
pub const NEW: &str = "--nueva-ventana";

/// Une las ventanas al icono de los accesos directos del instalador, que llevan el mismo `id`. Antes de abrir la primera.
#[cfg(windows)]
pub fn identify(id: &str) {
    let _ = unsafe { windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(&windows::core::HSTRING::from(id)) };
}

/// Proyectos que salen en la barra de tareas, para que el menú no se haga eterno.
#[cfg(windows)]
const PROJECTS: usize = 10;

/// Rehace el clic derecho del icono de la barra de tareas: proyectos fijados, recientes y «Nueva ventana».
/// Van como tareas y no como «recientes» de Windows, que no salen si la persona apagó los elementos recientes.
/// `list` da los proyectos: ruta, nombre y si está fijado, con los fijados primero.
#[cfg(windows)]
pub fn taskbar(id: String, list: impl FnOnce() -> Vec<(PathBuf, String, bool)> + Send + 'static) {
    use windows::{
        core::{Interface, Result, HSTRING},
        Win32::{
            Storage::EnhancedStorage::{PKEY_AppUserModel_IsDestListSeparator, PKEY_Title},
            System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, StructuredStorage::PROPVARIANT, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED},
            UI::Shell::{
                Common::{IObjectArray, IObjectCollection}, DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, PropertiesSystem::IPropertyStore, ShellLink,
            },
        },
    };
    static ONE: Mutex<()> = Mutex::new(()); // dos cambios seguidos: el último manda
    unsafe fn link(exe: &HSTRING, args: &str, title: &str, tip: &str) -> Result<IShellLinkW> {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(exe)?;
        link.SetArguments(&HSTRING::from(args))?;
        link.SetIconLocation(exe, 0)?;
        link.SetDescription(&HSTRING::from(tip))?;
        let store: IPropertyStore = link.cast()?;
        store.SetValue(&PKEY_Title, &PROPVARIANT::from(title))?;
        store.Commit()?;
        Ok(link)
    }
    unsafe fn separator() -> Result<IShellLinkW> {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let store: IPropertyStore = link.cast()?;
        store.SetValue(&PKEY_AppUserModel_IsDestListSeparator, &PROPVARIANT::from(true))?;
        store.Commit()?;
        Ok(link)
    }
    let make = move || -> Result<()> {
        let exe = HSTRING::from(std::env::current_exe().map_err(|_| windows::core::Error::from_thread())?.as_path());
        unsafe {
            let bar: ICustomDestinationList = CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
            bar.SetAppID(&HSTRING::from(id))?;
            let mut room = 0;
            let _: IObjectArray = bar.BeginList(&mut room)?;
            let tasks: IObjectCollection = CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
            let mut group = None; // una raya entre fijados, recientes y «Nueva ventana»
            for (path, name, pin) in list().into_iter().take(PROJECTS) {
                if group.is_some_and(|g| g != pin) {
                    tasks.AddObject(&separator()?)?;
                }
                group = Some(pin);
                let path = path.display().to_string();
                tasks.AddObject(&link(&exe, &format!("\"{path}\""), &name, &path)?)?;
            }
            if group.is_some() {
                tasks.AddObject(&separator()?)?;
            }
            tasks.AddObject(&link(&exe, NEW, "Nueva ventana", "Abre otra ventana de Beavon")?)?;
            bar.AddUserTasks(&tasks)?;
            bar.CommitList()
        }
    };
    // Hilo propio: COM se inicia por hilo, y no hace esperar a quien llama
    std::thread::spawn(move || unsafe {
        let _g = ONE.lock().unwrap_or_else(|e| e.into_inner());
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() {
            if let Err(e) = make() {
                eprintln!("sin menú en la barra de tareas: {e}");
            }
            CoUninitialize();
        }
    });
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Place {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    max: bool,
}

/// Pantalla: x, y, ancho y alto.
type Screen = (i32, i32, u32, u32);

/// Tamaño que cabe y, si la barra de título queda a la vista, el sitio. Sin eso, la ventana se perdería al quitar un monitor.
fn fit(p: Place, screens: &[Screen]) -> Option<(u32, u32, bool)> {
    let (cx, cy) = (p.x as i64 + p.w as i64 / 2, p.y as i64 + 20);
    let on = screens.iter().find(|s| cx >= s.0 as i64 && cx < s.0 as i64 + s.2 as i64 && cy >= s.1 as i64 && cy < s.1 as i64 + s.3 as i64);
    let s = on.or(screens.first())?;
    (p.w > 0 && p.h > 0).then(|| (p.w.min(s.2), p.h.min(s.3), on.is_some()))
}

/// Pone la ventana como quedó la última, o con ese tamaño en `at`, la enseña y apunta sus cambios. Si algo falla, se abre con el tamaño de siempre.
pub fn remember(win: &WebviewWindow, file: PathBuf, at: Option<(i32, i32)>) {
    let old: Option<Place> = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let old = match at {
        Some((x, y)) => {
            let s = old.map(|p| (p.w, p.h)).or_else(|| win.inner_size().ok().map(|s| (s.width, s.height)));
            s.map(|(w, h)| Place { x, y, w, h, max: false })
        }
        None => old,
    };
    let screens: Vec<Screen> = win.available_monitors().unwrap_or_default().iter().map(|m| (m.position().x, m.position().y, m.size().width, m.size().height)).collect();
    if let Some((p, (w, h, here))) = old.and_then(|p| Some((p, fit(p, &screens)?))) {
        if here {
            let _ = win.set_position(PhysicalPosition::new(p.x, p.y));
        }
        let _ = win.set_size(PhysicalSize::new(w, h));
        if p.max {
            let _ = win.maximize();
        }
    }
    let _ = win.show();
    let (w, now, saved) = (win.clone(), Mutex::new(old.unwrap_or_default()), Mutex::new(old));
    win.on_window_event(move |e| {
        match e {
            WindowEvent::Focused(true) => *w.state::<Windows>().last.lock().unwrap() = w.label().into(),
            WindowEvent::Destroyed => {
                let (app, l) = (w.app_handle().clone(), w.label().to_string());
                tauri::async_runtime::spawn(async move { app.state::<App>().leave(&l, None).await });
            }
            _ => {}
        }
        let mut p = now.lock().unwrap();
        match e {
            WindowEvent::Resized(_) | WindowEvent::Moved(_) if !w.is_minimized().unwrap_or(true) => {
                p.max = w.is_maximized().unwrap_or(false);
                // Maximizada se conserva el tamaño que tendrá al restaurarla
                if let (false, Ok(at), Ok(size)) = (p.max, w.outer_position(), w.inner_size()) {
                    (p.x, p.y, p.w, p.h) = (at.x, at.y, size.width, size.height);
                }
            }
            // También al perder el foco: si el equipo se apaga, no llega el aviso de cierre
            WindowEvent::Focused(false) | WindowEvent::CloseRequested { .. } => {
                let mut was = saved.lock().unwrap();
                if *was != Some(*p) && store::write(&file, serde_json::to_string(&*p).unwrap().as_bytes()).is_ok() {
                    *was = Some(*p);
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_in_sight() {
        let two = [(0, 0, 1920, 1040), (1920, 0, 2560, 1400)];
        let p = |x, y, w, h| Place { x, y, w, h, max: false };
        assert_eq!(fit(p(100, 50, 1300, 900), &two), Some((1300, 900, true)));
        assert_eq!(fit(p(2000, 50, 2400, 1300), &two), Some((2400, 1300, true)));
        // Sin el segundo monitor: vuelve al que hay y no se sale de él
        assert_eq!(fit(p(2000, 50, 2400, 1300), &two[..1]), Some((1920, 1040, false)));
        assert_eq!(fit(p(-32000, -32000, 1300, 900), &two), Some((1300, 900, false)));
        assert_eq!((fit(p(0, 0, 0, 0), &two), fit(p(0, 0, 9, 9), &[])), (None, None));
    }
}
