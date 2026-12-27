//! build.mjs pasa aquí el instalador NSIS que va dentro y el ejecutable de la app, del que se toman nombre, tamaño y versión.
use std::{env, fs, path::Path};

fn main() {
    let var = |k: &str| {
        println!("cargo:rerun-if-env-changed={k}");
        env::var(k).unwrap_or_else(|_| panic!("falta {k}: compila con `node build.mjs`"))
    };
    let (setup, app, version) = (var("BEAVON_SETUP"), var("BEAVON_APP"), var("BEAVON_VERSION"));
    println!("cargo:rerun-if-changed={setup}\ncargo:rerun-if-changed={app}");
    println!("cargo:rustc-env=SETUP={setup}\ncargo:rustc-env=VERSION={version}");
    println!("cargo:rustc-env=APP_EXE={}", Path::new(&app).file_name().unwrap().to_str().unwrap());
    println!("cargo:rustc-env=APP_SIZE={}", fs::metadata(&app).expect("no se encuentra BEAVON_APP").len());
    tauri_build::build()
}
