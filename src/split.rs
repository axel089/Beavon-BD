//! Divide un script SQL en sentencias respetando comillas, comentarios, dollar quoting, DELIMITER y triggers.
use crate::db::Engine;

#[derive(Clone, Copy, PartialEq)]
enum Tok {
    Semi,
    End,
    Other,
}

/// Rangos de bytes `(inicio, fin)` de cada sentencia, sin el delimitador.
pub fn split(engine: Engine, sql: &str) -> Vec<(usize, usize)> {
    scan(engine, sql.as_bytes(), &mut b";".to_vec(), true, false).0
}

/// COPY … FROM stdin: sus datos vienen detrás, en el propio archivo.
pub fn is_copy(sql: &[u8]) -> bool {
    let s = String::from_utf8_lossy(sql);
    let t = tokens(Engine::Postgres, &s);
    t.first().is_some_and(|x| x.is("COPY")) && t.windows(2).any(|w| w[0].is("FROM") && w[1].is("STDIN"))
}

/// Como `split`, para un trozo de archivo: devuelve también los bytes ya aprovechados. `delim` pasa de un trozo al siguiente.
/// `end`: no hay más texto detrás. `file`: aparta las órdenes de psql y se detiene tras un COPY con datos.
pub fn scan(engine: Engine, b: &[u8], delim: &mut Vec<u8>, end: bool, file: bool) -> (Vec<(usize, usize)>, usize) {
    let my = engine == Engine::Mysql;
    let pg = engine == Engine::Postgres;
    let mut out = vec![];
    let (mut i, mut start) = (0, 0);
    let mut content = false;
    let mut words: Vec<String> = vec![]; // primeras palabras de la sentencia
    let mut last_word = String::new();
    let mut compound = false;
    let mut prev = [Tok::Other; 2];

    macro_rules! finish {
        ($end:expr) => {
            if content {
                let raw = &b[start..$end];
                let s = start + (raw.len() - raw.trim_ascii_start().len());
                out.push((s, start + raw.trim_ascii_end().len()));
            }
            content = false;
            words.clear();
            last_word.clear();
            compound = false;
            prev = [Tok::Other; 2];
        };
    }

    while i < b.len() {
        let c = b[i];
        // DELIMITER es una orden del cliente, no del servidor
        if my && !content && (c == b'd' || c == b'D') && b.len() >= i + 10 && b[i..i + 9].eq_ignore_ascii_case(b"delimiter") && (b[i + 9] == b' ' || b[i + 9] == b'\t') {
            let eol = b[i..].iter().position(|&x| x == b'\n').map_or(b.len(), |p| i + p);
            if eol == b.len() && !end {
                break;
            }
            let d = b[i + 9..eol].trim_ascii();
            if !d.is_empty() {
                *delim = d.to_vec();
            }
            i = eol;
            start = i;
            continue;
        }
        if pg && file && !content && c == b'\\' {
            let eol = b[i..].iter().position(|&x| x == b'\n').map_or(b.len(), |p| i + p);
            if eol == b.len() && !end {
                break;
            }
            out.push((i, i + b[i..eol].trim_ascii_end().len()));
            i = eol;
            start = i;
            continue;
        }
        if b[i..].starts_with(delim) {
            if compound && delim == b";" && !(prev[0] == Tok::Semi && prev[1] == Tok::End) {
                prev = [prev[1], Tok::Semi];
                i += 1;
                continue;
            }
            let copy = pg && file && words.first().is_some_and(|w| w == "COPY") && is_copy(&b[start..i]);
            finish!(i);
            i += delim.len();
            start = i;
            if copy {
                break;
            }
            continue;
        }
        let next = b.get(i + 1).copied().unwrap_or(b' ');
        let line_comment = (c == b'-' && next == b'-' && (!my || b.get(i + 2).map_or(true, |x| x.is_ascii_whitespace()))) || (my && c == b'#');
        if line_comment {
            i = b[i..].iter().position(|&x| x == b'\n').map_or(b.len(), |p| i + p);
            continue;
        }
        if c == b'/' && next == b'*' {
            if my && b.get(i + 2) == Some(&b'!') {
                content = true;
            }
            let mut depth = 1;
            i += 2;
            while i < b.len() && depth > 0 {
                if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else if pg && b[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        content = true;
        if c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 {
            let s = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'$') || b[i] >= 0x80) && !(delim[0] == b'$' && b[i..].starts_with(delim)) {
                i += 1;
            }
            let w = String::from_utf8_lossy(&b[s..i]).to_ascii_uppercase();
            // E'...' de PostgreSQL admite escapes con barra invertida
            if pg && w == "E" && b.get(i) == Some(&b'\'') {
                i = skip_quoted(b, i, b'\'', true);
                prev = [prev[1], Tok::Other];
                continue;
            }
            if words.len() < 4 {
                words.push(w.clone());
                if engine == Engine::Sqlite && words[0] == "CREATE" && w == "TRIGGER" {
                    compound = true;
                }
            }
            if pg && w == "ATOMIC" && last_word == "BEGIN" {
                compound = true;
            }
            prev = [prev[1], if w == "END" { Tok::End } else { Tok::Other }];
            last_word = w;
            continue;
        }
        prev = [prev[1], Tok::Other];
        match c {
            b'\'' => i = skip_quoted(b, i, c, my),
            b'"' => i = skip_quoted(b, i, c, my),
            b'`' if !pg => i = skip_quoted(b, i, c, false),
            b'[' if engine == Engine::Sqlite => i = b[i..].iter().position(|&x| x == b']').map_or(b.len(), |p| i + p + 1),
            b'$' if pg => {
                let tag = b[i + 1..].iter().position(|&x| !(x.is_ascii_alphanumeric() || x == b'_' || x >= 0x80));
                match tag {
                    Some(n) if b[i + 1 + n] == b'$' && !b[i + 1].is_ascii_digit() => {
                        let t = &b[i..i + n + 2];
                        let body = i + t.len();
                        i = b[body..].windows(t.len()).position(|w| w == t).map_or(b.len(), |p| body + p + t.len());
                    }
                    _ => i += 1,
                }
            }
            _ => i += 1,
        }
    }
    if end && start < b.len() && i >= b.len() {
        finish!(b.len());
        start = b.len();
    }
    let _ = (content, compound, prev);
    (out, start)
}

pub fn skip_quoted(b: &[u8], mut i: usize, q: u8, backslash: bool) -> usize {
    i += 1;
    while i < b.len() {
        if backslash && b[i] == b'\\' {
            i += 2;
        } else if b[i] == q {
            if b.get(i + 1) != Some(&q) {
                return i + 1;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    b.len()
}

/// Sentencias de un script o, con `cursor` (posición en UTF-16, como en JavaScript), solo la que hay debajo.
pub fn pick(engine: Engine, sql: &str, cursor: Option<usize>) -> Vec<(usize, usize)> {
    let st = split(engine, sql);
    let Some(u16pos) = cursor else { return st };
    let (mut n, mut pos) = (0, sql.len());
    for (i, ch) in sql.char_indices() {
        if n >= u16pos {
            pos = i;
            break;
        }
        n += ch.len_utf16();
    }
    st.iter().find(|s| pos <= s.1 + 1).or(st.last()).copied().into_iter().collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Word,
    /// Nombre entre comillas.
    Name,
    Text,
    Num,
    Punct,
}

#[derive(Clone, Copy, Debug)]
pub struct Token<'a> {
    pub kind: Kind,
    pub s: &'a str,
}

impl Token<'_> {
    pub fn is(&self, w: &str) -> bool {
        matches!(self.kind, Kind::Word | Kind::Punct) && self.s.eq_ignore_ascii_case(w)
    }
    pub fn any(&self, l: &[&str]) -> bool {
        l.iter().any(|w| self.is(w))
    }
    /// Nombre sin comillas, si puede serlo.
    pub fn name(&self) -> Option<String> {
        match self.kind {
            Kind::Word => Some(self.s.into()),
            Kind::Name => {
                let q = if self.s.starts_with('[') { "]" } else { &self.s[..1] };
                Some(self.s[1..].strip_suffix(q).unwrap_or(&self.s[1..]).replace(&q.repeat(2), q))
            }
            _ => None,
        }
    }
}

/// Piezas de una sentencia, sin espacios ni comentarios.
pub fn tokens(engine: Engine, sql: &str) -> Vec<Token<'_>> {
    let b = sql.as_bytes();
    let (my, pg) = (engine == Engine::Mysql, engine == Engine::Postgres);
    let mut out: Vec<Token> = vec![];
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let from = i;
        let word = |x: u8| x.is_ascii_alphanumeric() || x == b'_' || x == b'$' || x >= 0x80;
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"--") && (!my || b.get(i + 2).map_or(true, |x| x.is_ascii_whitespace())) || (my && c == b'#') {
            i = b[i..].iter().position(|&x| x == b'\n').map_or(b.len(), |p| i + p);
            continue;
        }
        if b[i..].starts_with(b"/*") {
            let mut depth = 0;
            while i < b.len() {
                if b[i..].starts_with(b"/*") && (pg || depth == 0) {
                    depth += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            continue;
        }
        let kind = if c.is_ascii_digit() {
            while i < b.len() && (word(b[i]) || b[i] == b'.') {
                i += 1;
            }
            Kind::Num
        } else if c == b'$' && pg {
            let tag = b[i + 1..].iter().position(|&x| !(x.is_ascii_alphanumeric() || x == b'_' || x >= 0x80));
            match tag {
                Some(n) if b[i + 1 + n] == b'$' && !b[i + 1].is_ascii_digit() => {
                    let t = &b[i..i + n + 2];
                    i += t.len();
                    i = b[i..].windows(t.len()).position(|w| w == t).map_or(b.len(), |p| i + p + t.len());
                    Kind::Text
                }
                _ => {
                    i += 1;
                    Kind::Punct
                }
            }
        } else if word(c) {
            while i < b.len() && word(b[i]) {
                i += 1;
            }
            if pg && sql[from..i].eq_ignore_ascii_case("e") && b.get(i) == Some(&b'\'') {
                i = skip_quoted(b, i, b'\'', true);
                Kind::Text
            } else {
                Kind::Word
            }
        } else if c == b'\'' || (c == b'"' && my) {
            i = skip_quoted(b, i, c, my);
            Kind::Text
        } else if c == b'"' || (c == b'`' && !pg) {
            i = skip_quoted(b, i, c, false);
            Kind::Name
        } else if c == b'[' && engine == Engine::Sqlite {
            i = b[i..].iter().position(|&x| x == b']').map_or(b.len(), |p| i + p + 1);
            Kind::Name
        } else {
            i += 1;
            // Los operadores de comparación y «::» van enteros
            while i < b.len() && ((b"<>=!~".contains(&c) && b"<>=~*".contains(&b[i])) || (c == b':' && b[i] == b':')) {
                i += 1;
            }
            Kind::Punct
        };
        out.push(Token { kind, s: &sql[from..i] });
    }
    out
}

/// Un parámetro `:nombre` de una consulta.
#[derive(Debug)]
pub struct Param {
    pub at: usize,
    pub end: usize,
    /// Va tras LIMIT u OFFSET.
    pub count: bool,
}

/// Parámetros `:nombre` de una sentencia. No lo son `::tipo`, `:=`, los rangos `[1:n]` ni las etiquetas de un procedimiento.
pub fn params(engine: Engine, sql: &str) -> Vec<Param> {
    let t = tokens(engine, sql);
    if t.first().is_some_and(|x| x.is("CREATE")) && t.iter().take(12).any(|x| x.any(&["PROCEDURE", "FUNCTION", "TRIGGER", "EVENT", "PACKAGE"])) {
        return vec![];
    }
    let at = |x: &Token| x.s.as_ptr() as usize - sql.as_ptr() as usize;
    let (mut out, mut depth, mut count) = (vec![], 0, false);
    for (i, x) in t.iter().enumerate() {
        match x.s {
            "[" => depth += 1,
            "]" => depth -= 1,
            _ => {}
        }
        if x.kind == Kind::Word {
            let mine = i > 0 && t[i - 1].s == ":" && at(&t[i - 1]) + 1 == at(x);
            // «a:b» y «etiqueta:LOOP» llevan una palabra pegada delante
            let loose = i < 2 || !matches!(t[i - 2].kind, Kind::Word | Kind::Num | Kind::Name) || at(&t[i - 2]) + t[i - 2].s.len() < at(x) - 1;
            if mine && loose && depth == 0 {
                out.push(Param { at: at(x) - 1, end: at(x) + x.s.len(), count });
                continue;
            }
            count = x.any(&["LIMIT", "OFFSET"]);
        } else if !matches!(x.s, ":" | ",") {
            count &= x.kind == Kind::Num;
        }
    }
    out
}

/// Primera palabra clave, en mayúsculas, saltando comentarios y paréntesis.
pub fn keyword(sql: &str) -> String {
    let mut s = sql.trim_start();
    loop {
        s = s.trim_start_matches(|c: char| c.is_whitespace() || c == '(');
        if s.starts_with("--") || s.starts_with('#') {
            s = s.split_once('\n').map_or("", |x| x.1);
        } else if s.starts_with("/*") && !s.starts_with("/*!") {
            s = s.split_once("*/").map_or("", |x| x.1);
        } else {
            return s.chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>().to_ascii_uppercase();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(e: Engine, q: &str) -> Vec<&str> {
        split(e, q).into_iter().map(|(a, b)| &q[a..b]).collect()
    }
    #[test]
    fn basics() {
        assert_eq!(s(Engine::Mysql, "select 1; select ';' ;-- x;\n\n"), ["select 1", "select ';'"]);
        assert_eq!(s(Engine::Mysql, r"select 'a\';b'; select 2"), [r"select 'a\';b'", "select 2"]);
        assert_eq!(s(Engine::Sqlite, r"select 'a\'; select 2"), [r"select 'a\'", "select 2"]);
        assert_eq!(s(Engine::Mysql, "/*!40101 SET x=1 */;/* nada */;"), ["/*!40101 SET x=1 */"]);
        assert_eq!(s(Engine::Mysql, "select 5--1; # hola;\nselect 'ñ;'"), ["select 5--1", "# hola;\nselect 'ñ;'"]);
    }
    /// Leído a trozos de cualquier tamaño sale lo mismo que entero.
    #[test]
    fn by_parts() {
        let my = "-- ñ; x\nselect 'a;\\'ñ';\nDELIMITER $$\ncreate procedure p() begin select 1; end$$\nDELIMITER ;\n/*!40101 SET x=1 */;\nselect 3";
        let pg = "\\restrict aB1\nselect $a$;$a$;\n\\connect x\nselect 2;";
        for (e, q) in [(Engine::Mysql, my), (Engine::Postgres, pg)] {
            let whole = scan(e, q.as_bytes(), &mut b";".to_vec(), true, true).0;
            assert_eq!(whole.len(), 4);
            for step in 1..q.len() {
                let (mut at, mut have, mut d, mut out) = (0, 0, b";".to_vec(), vec![]);
                while have < q.len() {
                    have = (have + step).min(q.len());
                    let (v, used) = scan(e, &q.as_bytes()[at..have], &mut d, have == q.len(), true);
                    out.extend(v.iter().map(|x| (x.0 + at, x.1 + at)));
                    at += used;
                }
                assert_eq!(out, whole, "{step}");
            }
        }
        let c = "copy a (x) from stdin;\nit's; data\n\\.\nselect 1;";
        assert_eq!(scan(Engine::Postgres, c.as_bytes(), &mut b";".to_vec(), true, true), (vec![(0, 21)], 22));
    }
    #[test]
    fn dollar_and_nested() {
        assert_eq!(s(Engine::Postgres, "do $a$ begin; $$ ; end $a$; select $1; /* /* ; */ ; */ select 3").len(), 3);
        assert_eq!(s(Engine::Postgres, r"select E'\';', 'a\'; select 2").len(), 2);
        assert_eq!(s(Engine::Postgres, "create function f() returns int begin atomic select 1; select 2; end; select 9").len(), 2);
    }
    #[test]
    fn delimiter_and_trigger() {
        let q = "DELIMITER $$\ncreate procedure p() begin select 1; select 2; end$$\nDELIMITER ;\nselect 3;";
        assert_eq!(s(Engine::Mysql, q), ["create procedure p() begin select 1; select 2; end", "select 3"]);
        let t = "create trigger t after insert on a begin select case when 1 then 2 end; delete from b; end; select 1;";
        assert_eq!(s(Engine::Sqlite, t).len(), 2);
    }
    #[test]
    fn pieces() {
        let v = tokens(Engine::Postgres, "select \"a\"\"b\".c::text >= E'x\\'y' /* /* */ x */ -- z\n, $a$ delete $a$, 1.5");
        let s: Vec<_> = v.iter().map(|t| t.s).collect();
        assert_eq!(s, ["select", "\"a\"\"b\"", ".", "c", "::", "text", ">=", "E'x\\'y'", ",", "$a$ delete $a$", ",", "1.5"]);
        assert_eq!(v[1].name().unwrap(), "a\"b");
        assert_eq!(tokens(Engine::Mysql, "'a\\' delete ' `x`").len(), 2);
        assert_eq!(pick(Engine::Mysql, "select 1; select 2", Some(12)), [(10, 18)]);
    }
    #[test]
    fn keywords() {
        assert_eq!(keyword("-- a\n /* b */ (select 1)"), "SELECT");
    }
}
