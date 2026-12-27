//! Túnel SSH: escucha en un puerto de 127.0.0.1 y lleva cada conexión hasta el servidor de base de datos.
use crate::{db::Res, store};
use russh::{
    client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse},
    keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate},
    ChannelOpenFailure,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::{AbortHandle, JoinSet},
};

/// Marca del error que la interfaz convierte en pregunta: `HUELLA|servidor:puerto|tipo|huella`.
const ASK: &str = "HUELLA|";
const LIMIT: Duration = Duration::from_secs(10);

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ssh {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Archivo de clave privada; vacío si se entra con contraseña.
    #[serde(default)]
    pub key: String,
    /// Contraseña, o frase de la clave. No se guarda nunca con la conexión.
    #[serde(skip)]
    pub secret: String,
    /// Archivo con las huellas aceptadas.
    #[serde(skip)]
    pub hosts: PathBuf,
}

impl std::fmt::Debug for Ssh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}:{}", self.user, self.host, self.port)
    }
}

type Hosts = BTreeMap<String, String>;
/// Evita que dos escrituras a la vez pierdan una huella.
static WRITING: Mutex<()> = Mutex::new(());

fn hosts(file: &Path) -> Res<Hosts> {
    match std::fs::read_to_string(file) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("El archivo de huellas SSH está dañado ({}): {e}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Hosts::new()),
        Err(e) => Err(format!("No se pudieron leer las huellas SSH: {e}")),
    }
}

/// Guarda la huella que el usuario acaba de aceptar. No sustituye una que ya hubiera.
pub fn trust(file: &Path, host: &str, print: &str) -> Res<()> {
    let _g = WRITING.lock().unwrap();
    let mut all = hosts(file)?;
    if all.get(host).is_some_and(|p| p != print) {
        return Err(format!("Ya hay otra huella guardada para {host}."));
    }
    all.insert(host.into(), print.into());
    put(file, &all)
}

/// Olvida la huella guardada; la próxima conexión vuelve a preguntar.
pub fn forget(file: &Path, host: &str) -> Res<()> {
    let _g = WRITING.lock().unwrap();
    let mut all = hosts(file)?;
    all.remove(host);
    put(file, &all)
}

fn put(file: &Path, all: &Hosts) -> Res<()> {
    store::write(file, serde_json::to_string_pretty(all).unwrap().as_bytes()).map_err(|e| format!("No se pudo guardar la huella SSH: {e}"))
}

struct Client {
    at: String,
    known: Option<String>,
    /// Por qué se rechazó al servidor.
    why: Arc<Mutex<Option<String>>>,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, k: &PublicKeyOrCertificate) -> Result<bool, russh::Error> {
        let key = k.public_key();
        let print = key.fingerprint(HashAlg::Sha256).to_string();
        let why = match &self.known {
            Some(p) if *p == print => return Ok(true),
            Some(p) => format!(
                "La huella del servidor SSH {} ha cambiado y no se ha conectado. Puede que hayan reinstalado el servidor o que alguien se esté haciendo pasar por él. Guardada: {p}. Recibida: {print}. Si has comprobado que el cambio es legítimo, olvida la huella en «Editar conexión».",
                self.at
            ),
            None => format!("{ASK}{}|{}|{print}", self.at, key.algorithm()),
        };
        *self.why.lock().unwrap() = Some(why);
        Ok(false)
    }
}

async fn within<T, E>(what: &str, f: impl Future<Output = Result<T, E>>) -> Res<Result<T, E>> {
    tokio::time::timeout(LIMIT, f).await.map_err(|_| format!("Túnel SSH: {what} no respondió en {} segundos.", LIMIT.as_secs()))
}

async fn login(s: &Ssh) -> Res<Handle<Client>> {
    let at = format!("{}:{}", s.host, s.port);
    // La clave se lee antes de conectar: si falla, no hace falta molestar al servidor
    let key = if s.key.is_empty() {
        None
    } else {
        let phrase = (!s.secret.is_empty()).then_some(s.secret.as_str());
        Some(keys::load_secret_key(&s.key, phrase).map_err(|e| match e {
            keys::Error::IO(e) => format!("Túnel SSH: no se pudo leer la clave {}: {e}", s.key),
            keys::Error::KeyIsEncrypted => "Túnel SSH: la clave está protegida; escribe su frase.".into(),
            _ if phrase.is_some() => format!("Túnel SSH: no se pudo abrir la clave. Revisa la frase. ({e})"),
            e => format!("Túnel SSH: {} no es una clave privada válida. ({e})", s.key),
        })?)
    };
    let why = Arc::new(Mutex::new(None));
    let client = Client { at: at.clone(), known: hosts(&s.hosts)?.remove(&at), why: why.clone() };
    let mut config = client::Config::default();
    config.keepalive_interval = Some(Duration::from_secs(15));
    config.keepalive_max = 3;
    config.nodelay = true;
    let mut h = within(&at, client::connect(Arc::new(config), (s.host.as_str(), s.port), client)).await?.map_err(|e| {
        why.lock().unwrap().take().unwrap_or_else(|| match e {
            russh::Error::IO(e) => format!("Túnel SSH: no hay comunicación con {at}: {e}"),
            e => format!("Túnel SSH: {at} no completó la conexión: {e}"),
        })
    })?;
    let ok = within(&at, async {
        if let Some(k) = key {
            let hash = if k.algorithm().is_rsa() { h.best_supported_rsa_hash().await?.unwrap_or(Some(HashAlg::Sha256)) } else { None };
            return Ok(h.authenticate_publickey(&s.user, PrivateKeyWithHashAlg::new(Arc::new(k), hash)).await?.success());
        }
        if let AuthResult::Success = h.authenticate_password(&s.user, &s.secret).await? {
            return Ok(true);
        }
        // Muchos servidores piden la contraseña como pregunta interactiva; solo se contesta una vez
        let mut r = h.authenticate_keyboard_interactive_start(&s.user, None).await?;
        let mut sent = false;
        while let KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } = &r {
            if !prompts.is_empty() && std::mem::replace(&mut sent, true) {
                return Ok(false);
            }
            let answers = prompts.iter().map(|_| s.secret.clone()).collect();
            r = h.authenticate_keyboard_interactive_respond(answers).await?;
        }
        Ok::<_, russh::Error>(matches!(r, KeyboardInteractiveAuthResponse::Success))
    })
    .await?
    .map_err(|e| format!("Túnel SSH: {at} cortó al identificarse: {e}"))?;
    if !ok {
        return Err(format!("Túnel SSH: {at} rechazó {} de «{}».", if s.key.is_empty() { "la contraseña" } else { "la clave" }, s.user));
    }
    Ok(h)
}

pub struct Tunnel {
    pub port: u16,
    /// Último fallo del túnel, para no culpar a la base de datos.
    fail: Arc<Mutex<Option<String>>>,
    task: AbortHandle,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.task.abort(); // con ella caen las conexiones en curso y la sesión SSH
    }
}

impl Tunnel {
    pub async fn open(ssh: &Ssh, host: &str, port: u16) -> Res<Tunnel> {
        let first = login(ssh).await?;
        let l = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| format!("Túnel SSH: no se pudo abrir un puerto local: {e}"))?;
        let local = l.local_addr().map_err(|e| e.to_string())?.port();
        let fail = Arc::new(Mutex::new(None));
        let link = Arc::new(Link { ssh: ssh.clone(), host: host.into(), port, handle: tokio::sync::Mutex::new(first), fail: fail.clone() });
        let task = tokio::spawn(async move {
            let mut live = JoinSet::new();
            loop {
                tokio::select! {
                    s = l.accept() => match s {
                        Ok((s, _)) => { live.spawn(link.clone().carry(s)); }
                        Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                    },
                    Some(_) = live.join_next() => {}
                }
            }
        })
        .abort_handle();
        Ok(Tunnel { port: local, fail, task })
    }

    /// Fallo del túnel ocurrido desde la última consulta.
    pub fn failure(&self) -> Option<String> {
        self.fail.lock().unwrap().take()
    }
}

struct Link {
    ssh: Ssh,
    host: String,
    port: u16,
    handle: tokio::sync::Mutex<Handle<Client>>,
    fail: Arc<Mutex<Option<String>>>,
}

impl Link {
    async fn carry(self: Arc<Self>, mut local: TcpStream) {
        let _ = local.set_nodelay(true);
        match self.channel().await {
            Ok(c) => {
                *self.fail.lock().unwrap() = None;
                let _ = tokio::io::copy_bidirectional(&mut local, &mut c.into_stream()).await;
            }
            // Se anota antes de cerrar el socket: quien esperaba lo encuentra ya escrito
            Err(m) => *self.fail.lock().unwrap() = Some(m),
        }
    }

    /// Abre el camino hasta la base; si la sesión SSH se había caído, entra otra vez.
    async fn channel(&self) -> Res<russh::Channel<client::Msg>> {
        let mut h = self.handle.lock().await;
        let mut fresh = false;
        loop {
            if h.is_closed() {
                *h = login(&self.ssh).await?;
                fresh = true;
            }
            let to = format!("{}:{}", self.host, self.port);
            let open = h.channel_open_direct_tcpip(self.host.as_str(), self.port.into(), "127.0.0.1", 0);
            // Una sesión que murió en silencio no contesta: se espera menos y se entra otra vez
            let e = match tokio::time::timeout(if fresh { LIMIT } else { LIMIT / 2 }, open).await {
                Ok(Ok(c)) => return Ok(c),
                Ok(Err(e)) => e,
                Err(_) => russh::Error::ConnectionTimeout,
            };
            return Err(match e {
                russh::Error::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited) => "Túnel SSH: el servidor SSH no permite reenviar puertos a este usuario.".into(),
                russh::Error::ChannelOpenFailure(_) => format!("El túnel SSH funciona, pero desde ese servidor no se llega a la base de datos en {to}."),
                _ if !fresh => {
                    *h = login(&self.ssh).await?;
                    fresh = true;
                    continue;
                }
                e => format!("Túnel SSH: se cortó la conexión: {e}"),
            });
        }
    }
}
