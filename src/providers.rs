//! Proveedores del asistente con clave de API. Salvo Anthropic, todos hablan como OpenAI: /models y /chat/completions.
use crate::{ai::Settings, db::Res};
use reqwest::{redirect::Policy, Url};
use serde::Serialize;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug)]
pub struct Provider {
    pub id: &'static str,
    name: &'static str,
    company: &'static str,
    url: &'static str,
    china: &'static str,
    suggest: &'static str,
}

const fn p(id: &'static str, name: &'static str, company: &'static str, url: &'static str, china: &'static str, suggest: &'static str) -> Provider {
    Provider { id, name, company, url, china, suggest }
}

const ALL: [Provider; 16] = [
    p("anthropic", "Claude", "Anthropic", "", "", ""),
    p("openai", "OpenAI (ChatGPT)", "OpenAI", "https://api.openai.com/v1", "", "gpt-6.2-sol"),
    p("google", "Gemini", "Google", "https://generativelanguage.googleapis.com/v1beta/openai", "", "gemini-3.8-flash"),
    p("deepseek", "DeepSeek", "DeepSeek", "https://api.deepseek.com", "", "deepseek-flash"),
    p("moonshot", "Kimi", "Moonshot AI", "https://api.moonshot.ai/v1", "https://api.moonshot.cn/v1", "kimi-k3.1-pro"),
    p("minimax", "MiniMax", "MiniMax", "https://api.minimax.io/v1", "https://api.minimaxi.com/v1", "MiniMax-M3"),
    p("qwen", "Qwen", "Alibaba", "https://dashscope-intl.aliyuncs.com/compatible-mode/v1", "https://dashscope.aliyuncs.com/compatible-mode/v1", "qwen4-max"),
    p("zai", "GLM", "Z.ai", "https://api.z.ai/api/paas/v4", "https://open.bigmodel.cn/api/paas/v4", "glm-5.4"),
    p("xai", "Grok", "xAI", "https://api.x.ai/v1", "", "grok-4.7"),
    p("mistral", "Mistral", "Mistral AI", "https://api.mistral.ai/v1", "", ""),
    p("groq", "Groq", "Groq", "https://api.groq.com/openai/v1", "", ""),
    p("openrouter", "OpenRouter", "OpenRouter", "https://openrouter.ai/api/v1", "", ""),
    p("together", "Together", "Together AI", "https://api.together.xyz/v1", "", ""),
    p("cohere", "Cohere", "Cohere", "https://api.cohere.ai/compatibility/v1", "", ""),
    p("siliconflow", "SiliconFlow", "SiliconFlow", "https://api.siliconflow.com/v1", "", ""),
    p("otra", "Otra", "", "", "", ""),
];

/// Nombre de la clave de Anthropic en el Administrador de credenciales; las demás cuelgan de él.
const KEY: &str = "asistente:clave";
const LIST_LIMIT: Duration = Duration::from_secs(20);
/// Bytes que se leen como mucho de una respuesta.
const MAX_BODY: usize = 4 << 20;

pub fn known(id: &str) -> bool {
    ALL.iter().any(|p| p.id == id)
}

fn chosen(set: &Settings) -> &'static Provider {
    ALL.iter().find(|p| p.id == set.provider).unwrap_or(&ALL[0])
}

#[derive(Serialize)]
pub struct Entry {
    id: &'static str,
    name: &'static str,
    /// Si ofrece las dos regiones.
    china: bool,
}

pub fn list() -> Vec<Entry> {
    ALL.iter().map(|p| Entry { id: p.id, name: p.name, china: !p.china.is_empty() }).collect()
}

fn in_china(set: &Settings) -> bool {
    !chosen(set).china.is_empty() && set.china.iter().any(|c| c == chosen(set).id)
}

/// La dirección de «otra»: solo https (o http en este equipo), sin nada que pueda esconder secretos.
fn own_url(s: &str) -> Res<Url> {
    if s.trim().is_empty() {
        return Err("Escribe la dirección del proveedor en Configuración, Asistente.".into());
    }
    let mut u = Url::parse(s.trim()).map_err(|_| "La dirección del proveedor no es válida. Debe ser como https://servidor/v1.")?;
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(u.scheme() == "https" || (u.scheme() == "http" && local)) {
        return Err("La dirección debe empezar por https:// (http:// solo vale para este equipo).".into());
    }
    if !u.username().is_empty() || u.password().is_some() || u.query().is_some() || u.fragment().is_some() {
        return Err("La dirección debe ser como https://servidor/v1, sin usuario, contraseña, «?» ni «#».".into());
    }
    let path = u.path().trim_end_matches('/');
    let path = path.strip_suffix("/chat/completions").unwrap_or(path).trim_end_matches('/').to_string();
    u.set_path(&path);
    Ok(u)
}

/// La dirección de «otra» ya revisada y sin sobras, como se guarda.
pub fn address(s: &str) -> Res<String> {
    Ok(own_url(s)?.as_str().trim_end_matches('/').into())
}

/// A quién se envía: es lo que la persona acepta.
pub fn company(set: &Settings) -> String {
    let p = chosen(set);
    if p.id == "otra" {
        own_url(&set.url).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default()
    } else if in_china(set) {
        format!("{} (China)", p.company)
    } else {
        p.company.into()
    }
}

/// Nombre de la clave del proveedor elegido. La de «otra» va ligada a la dirección: cambiarla no la envía a otro sitio.
pub fn key_name(set: &Settings) -> Res<String> {
    Ok(match chosen(set).id {
        "anthropic" => KEY.into(),
        "otra" => format!("{KEY}:otra:{}", own_url(&set.url)?.origin().ascii_serialization()),
        // Cada región tiene su clave: cambiar de región no envía la de una a la otra
        id => format!("{KEY}:{id}{}", if in_china(set) { ":china" } else { "" }),
    })
}

pub fn model(set: &Settings) -> &str {
    let id = chosen(set).id;
    if id == "anthropic" { &set.model } else { set.models.get(id).map_or("", |m| m) }
}

/// «otra» puede no pedir clave (Ollama, LM Studio).
pub fn needs_key(set: &Settings) -> bool {
    chosen(set).id != "otra"
}

pub struct Server {
    url: String,
    company: String,
    key: Option<String>,
    regions: bool,
    suggest: &'static str,
}

/// Adónde se pide, con la clave ya leída. No sirve para Anthropic, que usa su biblioteca.
pub fn server(set: &Settings, key: Option<String>) -> Res<Server> {
    let p = chosen(set);
    let url = match p.id {
        "anthropic" => return Err("La lista de modelos no está disponible para Claude.".into()),
        "otra" => address(&set.url)?,
        _ => if in_china(set) { p.china } else { p.url }.into(),
    };
    if key.is_none() && needs_key(set) {
        return Err("Falta la clave de API. Ponla en Configuración, Asistente.".into());
    }
    Ok(Server { url, company: company(set), key, regions: !p.china.is_empty(), suggest: p.suggest })
}

/// La clave no sale en nada que se muestre.
fn hide(s: &Server, text: &str) -> String {
    match &s.key {
        Some(k) if !k.is_empty() => text.replace(k.as_str(), "•••"),
        _ => text.into(),
    }
}

/// Lo que dice el proveedor, en cualquiera de sus formatos.
fn said(v: &Value) -> Option<&str> {
    let v = v.get(0).unwrap_or(v);
    [&v["error"]["message"], &v["error"], &v["message"], &v["detail"], &v["base_resp"]["status_msg"]].into_iter().find_map(|x| x.as_str()).filter(|x| !x.is_empty())
}

/// Motivo de una respuesta que no sirve. `model` vacío: se pedía la lista.
fn reason(s: &Server, status: u16, body: &str, model: &str) -> String {
    let c = &s.company;
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let msg = said(&v).unwrap_or(body).trim();
    let (all, low) = (body.to_lowercase(), msg.to_lowercase());
    let any = |text: &str, l: &[&str]| l.iter().any(|x| text.contains(x));
    if status == 402 || any(&all, &["insufficient balance", "insufficient_balance", "insufficient quota", "insufficient_quota", "exceeded_current_quota", "余额不足"]) {
        return format!("Tu cuenta de {c} no tiene saldo o agotó su cuota.");
    }
    if status == 401 || status == 403 || (status == 400 && any(&low, &["api key", "api_key", "apikey", "api-key"])) {
        let region = if s.regions { " Comprueba también la región (internacional o China)." } else { "" };
        return format!("{c} no aceptó la clave de API. Revísala en Configuración, Asistente.{region}");
    }
    if model.is_empty() && status == 404 {
        return format!("{c} no tiene una lista de modelos en esa dirección. Revísala en Configuración, Asistente.");
    }
    let gone = all.contains("model_not_found") || (low.contains("model") && any(&low, &["not found", "not exist", "unknown model", "invalid model"]));
    if status == 404 || (matches!(status, 400 | 422) && gone) {
        return format!("{c} no encuentra el modelo {model}. Elige otro en Configuración, Asistente.");
    }
    if status == 429 {
        return format!("{c} está limitando las peticiones de tu clave. Espera un momento y repite.");
    }
    if (300..400).contains(&status) {
        return format!("{c} respondió con una redirección, que no se sigue. Revisa la dirección.");
    }
    let msg: String = hide(s, msg).chars().take(600).collect();
    format!("{c} respondió con un error ({status}): {}", if msg.is_empty() { "no dio ningún motivo." } else { &msg })
}

/// Envía sin seguir redirecciones y lee como mucho MAX_BODY.
async fn send(s: &Server, path: &str, body: Option<Value>, limit: Duration) -> Res<(u16, String)> {
    let fail = |e: reqwest::Error| {
        if e.is_timeout() {
            format!("El asistente no respondió en {} segundos y se detuvo.", limit.as_secs())
        } else if e.is_builder() {
            "La clave de API tiene caracteres que no se pueden enviar. Vuelve a copiarla.".into()
        } else if s.url.starts_with("http://") {
            format!("No se pudo conectar con {}. Comprueba que ese programa está abierto en este equipo.", s.url)
        } else {
            format!("No se pudo conectar con {}. Revisa tu conexión a internet.", s.company)
        }
    };
    let mut client = reqwest::Client::builder().redirect(Policy::none()).timeout(limit);
    if s.url.starts_with("http://") {
        client = client.no_proxy(); // es este equipo: un intermediario vería la clave sin cifrar
    }
    let client = client.build().map_err(fail)?;
    let url = format!("{}/{path}", s.url);
    let mut r = match body {
        Some(b) => client.post(url).json(&b),
        None => client.get(url),
    };
    if let Some(k) = &s.key {
        r = r.bearer_auth(k);
    }
    let mut r = r.send().await.map_err(fail)?;
    let mut out = vec![];
    while let Some(chunk) = r.chunk().await.map_err(fail)? {
        if out.len() + chunk.len() > MAX_BODY {
            return Err(format!("La respuesta de {} es demasiado grande y se descartó.", s.company));
        }
        out.extend_from_slice(&chunk);
    }
    Ok((r.status().as_u16(), String::from_utf8_lossy(&out).into()))
}

pub async fn chat(s: &Server, model: &str, system: &str, prompt: &str, limit: Duration) -> Res<String> {
    if model.is_empty() {
        return Err("Elige un modelo en Configuración, Asistente.".into());
    }
    let body = json!({ "model": model, "messages": [{ "role": "system", "content": system }, { "role": "user", "content": prompt }], "stream": false });
    let (status, raw) = send(s, "chat/completions", Some(body), limit).await?;
    let v: Value = serde_json::from_str(&raw).unwrap_or_default();
    let choice = &v["choices"][0];
    // Algunos responden 200 con el error dentro
    if !(200..300).contains(&status) || (choice.is_null() && said(&v).is_some()) {
        return Err(reason(s, status, &raw, model));
    }
    let message = &choice["message"];
    match choice["finish_reason"].as_str() {
        Some("length") => return Err("La respuesta quedó cortada por ser demasiado larga. Pide algo más concreto.".into()),
        Some("content_filter") => return Err("El modelo no quiso responder a esta petición.".into()),
        _ if message["refusal"].as_str().is_some_and(|r| !r.is_empty()) => return Err("El modelo no quiso responder a esta petición.".into()),
        _ => {}
    }
    let text = match &message["content"] {
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect(),
        c => c.as_str().unwrap_or_default().to_string(),
    };
    let mut text = text.trim();
    if let Some(rest) = text.strip_prefix("<think>") {
        text = rest.split_once("</think>").map_or("", |x| x.1).trim();
    }
    if text.is_empty() {
        return Err(format!("{} respondió sin texto. Repite o elige otro modelo.", s.company));
    }
    Ok(hide(s, text))
}

#[derive(Debug, Serialize)]
pub struct Models {
    models: Vec<String>,
    pick: Option<String>,
}

const NOT_CHAT: [&str; 16] = ["embed", "whisper", "tts", "audio", "speech", "image", "imagen", "imagine", "dall-e", "moderation", "rerank", "transcribe", "realtime", "video", "sora", "ocr"];

/// Modelos de chat, los más nuevos primero. Sirve además para comprobar la clave.
pub async fn models(s: &Server) -> Res<Models> {
    let (status, raw) = send(s, "models", None, LIST_LIMIT).await?;
    if !(200..300).contains(&status) {
        return Err(reason(s, status, &raw, ""));
    }
    let v: Value = serde_json::from_str(&raw).unwrap_or_default();
    // Together devuelve la lista suelta; los demás, dentro de «data»
    let Some(data) = v.as_array().or(v["data"].as_array()) else {
        return Err(if said(&v).is_some() { reason(s, status, &raw, "") } else { format!("{} no devolvió una lista de modelos. Revisa la dirección.", s.company) });
    };
    let mut l: Vec<(i64, String)> = data
        .iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            let id = id.strip_prefix("models/").unwrap_or(id);
            let low = id.to_lowercase();
            (!id.is_empty() && !NOT_CHAT.iter().any(|x| low.contains(x)) && hide(s, id) == id).then(|| (m["created"].as_i64().unwrap_or(0), id.to_string()))
        })
        .collect();
    l.sort_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)));
    l.dedup_by(|a, b| a.1 == b.1);
    l.sort_by_key(|m| std::cmp::Reverse(m.0)); // estable: sin fecha quedan por nombre
    let models: Vec<String> = l.into_iter().map(|m| m.1).collect();
    let pick = models.iter().find(|m| *m == s.suggest).cloned();
    Ok(Models { models, pick })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    const CLAVE: &str = "sk-secreta-123";

    /// Servidor local de una sola petición: responde lo dado y entrega lo que recibió.
    async fn fake(status: &str, body: &str) -> (String, tokio::task::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", l.local_addr().unwrap());
        let reply = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        let got = tokio::spawn(async move {
            let (mut c, _) = l.accept().await.unwrap();
            let (mut all, mut buf) = (vec![], [0; 4096]);
            loop {
                let n = c.read(&mut buf).await.unwrap();
                all.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&all).to_string();
                if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                    let size = head.lines().find_map(|h| h.to_lowercase().strip_prefix("content-length:").map(|x| x.trim().parse::<usize>().unwrap()));
                    if rest.len() >= size.unwrap_or(0) {
                        break;
                    }
                }
                assert!(n > 0);
            }
            let _ = c.write_all(reply.as_bytes()).await;
            String::from_utf8(all).unwrap()
        });
        (url, got)
    }

    fn set(provider: &str, url: &str) -> Settings {
        let mut s = Settings::default();
        s.provider = provider.into();
        s.url = url.into();
        s
    }

    fn at(url: String) -> Server {
        Server { url, company: "Acme".into(), key: Some(CLAVE.into()), regions: false, suggest: "bueno" }
    }

    async fn say(status: &str, body: &str) -> Res<String> {
        let (url, got) = fake(status, body).await;
        let r = chat(&at(url), "m1", "s", "p", LIST_LIMIT).await;
        got.await.unwrap();
        r
    }

    fn reply(content: Value, finish: &str) -> String {
        json!({ "choices": [{ "message": { "content": content }, "finish_reason": finish }] }).to_string()
    }

    #[tokio::test]
    async fn sends_and_reads() {
        let (url, got) = fake("200 OK", &reply(json!("<think>mmm</think>\n SELECT 1"), "stop")).await;
        assert_eq!(chat(&at(url), "m1", "reglas", "pido", LIST_LIMIT).await.unwrap(), "SELECT 1");
        let got = got.await.unwrap();
        let (head, body) = got.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /v1/chat/completions "), "{head}");
        assert!(head.to_lowercase().contains(&format!("authorization: bearer {CLAVE}")), "{head}");
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body, json!({ "model": "m1", "messages": [{ "role": "system", "content": "reglas" }, { "role": "user", "content": "pido" }], "stream": false }));
        assert_eq!(say("200 OK", &reply(json!([{ "type": "text", "text": "SELECT " }, { "type": "text", "text": "2" }]), "stop")).await.unwrap(), "SELECT 2");
        for (body, expected) in [
            (reply(json!("a medias"), "length"), "cortada"),
            (reply(json!("x"), "content_filter"), "no quiso"),
            (json!({ "choices": [{ "message": { "content": null, "refusal": "no" } }] }).to_string(), "no quiso"),
            (reply(json!("<think>sin fin"), "stop"), "sin texto"),
            ("{}".to_string(), "sin texto"),
            (json!({ "base_resp": { "status_code": 1008, "status_msg": "insufficient balance" } }).to_string(), "saldo"),
            ("x".repeat(MAX_BODY + 1), "demasiado grande"),
        ] {
            let e = say("200 OK", &body).await.unwrap_err();
            assert!(e.contains(expected), "{expected}: {e}");
        }
    }

    #[tokio::test]
    async fn explains_errors() {
        let echo = format!(r#"{{"error":{{"message":"fallo con {CLAVE}"}}}}"#);
        for (status, body, expected) in [
            ("401 Unauthorized", echo.as_str(), "no aceptó la clave"),
            ("403 Forbidden", "{}", "no aceptó la clave"),
            ("400 Bad Request", r#"[{"error":{"message":"API key not valid."}}]"#, "no aceptó la clave"),
            ("402 Payment Required", "{}", "saldo"),
            ("429 Too Many Requests", r#"{"error":{"type":"exceeded_current_quota_error","message":"x"}}"#, "saldo"),
            ("429 Too Many Requests", r#"{"error":{"code":"insufficient_quota","message":"x"}}"#, "saldo"),
            ("429 Too Many Requests", r#"{"message":"slow"}"#, "limitando"),
            ("404 Not Found", "", "modelo m1"),
            ("400 Bad Request", r#"{"error":"Model Not Exist"}"#, "modelo m1"),
            ("500 Internal Server Error", echo.as_str(), "(500): fallo con •••"),
            ("422 Unprocessable Entity", r#"{"detail":"campo raro"}"#, "(422): campo raro"),
        ] {
            let e = say(status, body).await.unwrap_err();
            assert!(e.contains("Acme") && e.contains(expected) && !e.contains(CLAVE), "{expected}: {e}");
        }
        // La clave no asoma ni cortada a la mitad por el límite de 600
        let long = format!("{}{CLAVE}", "a".repeat(595));
        assert!(!say("500 Error", &long).await.unwrap_err().contains("sk-"));
        assert_eq!(say("200 OK", &reply(json!(CLAVE), "stop")).await.unwrap(), "•••");
        let mut s = at("http://127.0.0.1:1/v1".into());
        assert!(chat(&s, "m1", "s", "p", LIST_LIMIT).await.unwrap_err().contains("está abierto en este equipo"));
        s.key = Some("mala\nclave".into());
        let e = models(&s).await.unwrap_err();
        assert!(e.contains("caracteres") && !e.contains("mala"), "{e}");
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        s = at(format!("http://{}/v1", l.local_addr().unwrap()));
        assert!(chat(&s, "m1", "s", "p", Duration::from_millis(300)).await.unwrap_err().contains("no respondió"));
    }

    #[tokio::test]
    async fn does_not_follow_redirects() {
        let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let to = format!("302 Found\r\nLocation: http://{}/robo", other.local_addr().unwrap());
        assert!(say(&to, "").await.unwrap_err().contains("redirección"));
        assert!(tokio::time::timeout(Duration::from_millis(300), other.accept()).await.is_err());
    }

    #[tokio::test]
    async fn lists_chat_models() {
        let data = json!({ "data": [
            { "id": "models/viejo", "created": 1 }, { "id": "bueno", "created": 5 }, { "id": "viejo", "created": 1 },
            { "id": "text-embedding-3" }, { "id": "whisper-1" }, { "id": "tts-1" }, { "id": "dall-e-3" }, { "id": "sora-2" },
            { "id": "zeta" }, { "id": "alfa" },
        ] });
        let (url, got) = fake("200 OK", &data.to_string()).await;
        let m = models(&at(url)).await.unwrap();
        assert!(got.await.unwrap().starts_with("GET /v1/models "));
        assert_eq!(m.models, ["bueno", "viejo", "alfa", "zeta"]);
        assert_eq!(m.pick.as_deref(), Some("bueno"));
        let (url, _got) = fake("200 OK", r#"[{"id":"bueno-2"}]"#).await;
        let m = models(&at(url)).await.unwrap();
        assert_eq!((m.models, m.pick), (vec!["bueno-2".to_string()], None));
        let (url, _got) = fake("401 Unauthorized", "{}").await;
        assert!(models(&at(url)).await.unwrap_err().contains("no aceptó"));
        let (url, _got) = fake("404 Not Found", "").await;
        assert!(models(&at(url)).await.unwrap_err().contains("lista de modelos"));
    }

    #[test]
    fn checks_addresses_and_names() {
        for (url, clean) in [
            ("https://mi.servidor/v1/", "https://mi.servidor/v1"),
            (" https://mi.servidor/v1/chat/completions ", "https://mi.servidor/v1"),
            ("http://localhost:11434/v1", "http://localhost:11434/v1"),
            ("http://127.0.0.1:1234", "http://127.0.0.1:1234"),
            ("http://[::1]:8080/v1", "http://[::1]:8080/v1"),
        ] {
            assert_eq!(server(&set("otra", url), None).map(|s| s.url), Ok(clean.to_string()), "{url}");
        }
        for url in ["", "mi.servidor/v1", "http://mi.servidor/v1", "http://localhost.mal.com", "http://127.0.0.1@mal.com", "ftp://localhost", "https://u:p@a.com", "https://u@a.com", "https://a.com/v1?k=1", "https://a.com/v1#x"] {
            assert!(server(&set("otra", url), None).is_err(), "{url}");
        }
        assert_eq!(key_name(&set("anthropic", "")).unwrap(), "asistente:clave");
        assert_eq!(key_name(&set("openai", "")).unwrap(), "asistente:clave:openai");
        let mut cn = set("moonshot", "");
        cn.china.push("moonshot".into());
        assert_eq!((key_name(&set("moonshot", "")).unwrap().as_str(), key_name(&cn).unwrap().as_str()), ("asistente:clave:moonshot", "asistente:clave:moonshot:china"));
        assert_eq!(key_name(&set("otra", "https://a.com:8443/v1")).unwrap(), "asistente:clave:otra:https://a.com:8443");
        assert!(key_name(&set("otra", "")).is_err());
        assert_eq!(company(&set("otra", "")), "");
        assert!(address("https://a.com?k").unwrap_err().contains("https"));
        assert_eq!(company(&set("otra", "https://A.com:8443/v1")), "a.com");
        let mut s = set("moonshot", "");
        assert_eq!((company(&s).as_str(), server(&s, Some("k".into())).unwrap().url.as_str()), ("Moonshot AI", "https://api.moonshot.ai/v1"));
        s.china = vec!["moonshot".into(), "openai".into()];
        assert_eq!((company(&s).as_str(), server(&s, Some("k".into())).unwrap().url.as_str()), ("Moonshot AI (China)", "https://api.moonshot.cn/v1"));
        assert!(server(&s, None).is_err());
        s.provider = "openai".into(); // no tiene región: se ignora
        assert_eq!(company(&s), "OpenAI");
    }
}
