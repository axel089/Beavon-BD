// Programa falso para las pruebas del asistente: responde como Claude Code (JSON) o como Codex (una línea JSON por suceso).
use std::io::Read;
fn main() {
    let first = std::env::args().nth(1).unwrap_or_default();
    if first == "auth" || first == "login" {
        return println!(r#"{{"loggedIn":true,"subscriptionType":"pro"}}"#);
    }
    let codex = first == "exec";
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s).unwrap();
    let has = |k: &str| s.contains(k);
    let end = |claude: &str, codex_out: &str, code: i32| {
        println!("{}", if codex { codex_out } else { claude });
        std::process::exit(code)
    };
    if has("ESPERA") {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
    if has("SESION") {
        if codex {
            eprintln!("Error: 401 Unauthorized");
        }
        end(r#"{"is_error":true,"result":"Not logged in · Please run /login"}"#, "", 1);
    }
    if has("LIMITE") {
        end(r#"{"is_error":true,"result":"You've hit your usage limit"}"#, r#"{"type":"turn.failed","error":{"message":"You've hit your usage limit"}}"#, 1);
    }
    if has("BASURA") {
        end("no es json", "no es json", 0);
    }
    if has("ORDEN") {
        println!(r#"{{"type":"item.completed","item":{{"type":"command_execution","command":"dir"}}}}"#);
    }
    if has("BORRA") {
        end(r#"{"is_error":false,"result":"```sql\nDELETE FROM clientes WHERE id = 1;\n```"}"#, "", 0);
    }
    if has("ñandú") {
        end(r#"{"is_error":false,"result":"```sql\nSELECT 'ñandú';\n```"}"#, r#"{"type":"item.completed","item":{"type":"agent_message","text":"```sql\nSELECT 'ñandú';\n```"}}"#, 0);
    }
    end(r#"{"is_error":false,"result":"No hay tabla de eso."}"#, r#"{"type":"item.completed","item":{"type":"agent_message","text":"No hay tabla de eso."}}"#, 0);
}
