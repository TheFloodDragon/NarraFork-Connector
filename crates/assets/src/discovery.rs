use crate::{
    invalid,
    policy::{resolve, Kind},
    Error, Result,
};
use cssparser::{ParseError, Parser, Token as Css};
use ress::{tokens::Token as Js, Scanner};
use scraper::{ElementRef, Html, Selector};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use url::Url;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Reference {
    pub literal: String,
    pub url: String,
    pub required: bool,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Dependencies {
    pub base: String,
    pub references: Vec<Reference>,
    pub has_uncovered: bool,
}
struct Collector<'a> {
    mount: &'a Url,
    base: Url,
    refs: BTreeMap<(String, String), bool>,
    uncovered: bool,
    bytes: usize,
}
impl Collector<'_> {
    fn add(&mut self, raw: &str, required: bool) -> Result<()> {
        let raw = raw.trim();
        if raw.starts_with('#') || raw.starts_with("data:") {
            return Ok(());
        }
        let resolved = resolve(self.mount, &self.base, raw).and_then(|u| {
            Kind::for_url(self.mount, &u)?;
            Ok(u)
        });
        match resolved {
            Ok(u) => {
                let key = (raw.to_owned(), u.to_string());
                if !self.refs.contains_key(&key) {
                    self.bytes += key.0.len() + key.1.len() + 32;
                }
                if self.refs.len() >= 3000 || self.bytes > 256 * 1024 {
                    return Err(Error::Budget);
                }
                self.refs
                    .entry(key)
                    .and_modify(|b| *b |= required)
                    .or_insert(required);
            }
            Err(e) if required => return Err(e),
            Err(_) => self.uncovered = true,
        }
        Ok(())
    }
    fn require_kind(&self, raw: &str, expected: Kind) -> Result<()> {
        let url = resolve(self.mount, &self.base, raw.trim())?;
        if Kind::for_url(self.mount, &url)? != expected {
            return Err(invalid("reference type does not match HTML element"));
        }
        Ok(())
    }
}
fn live(el: &ElementRef<'_>) -> bool {
    el.value().name.ns.as_str() == "http://www.w3.org/1999/xhtml"
        && !el
            .ancestors()
            .filter_map(ElementRef::wrap)
            .any(|n| matches!(n.value().name(), "template" | "noscript" | "svg" | "math"))
}
fn html(src: &str, c: &mut Collector<'_>) -> Result<()> {
    if src.len() > 512 * 1024 {
        return Err(Error::Budget);
    }
    let dom = Html::parse_document(src);
    let root = Selector::parse("div#root,main#root,div#app,main#app").expect("constant selector");
    if !dom.select(&root).any(|e| live(&e)) {
        return Err(invalid("no supported application root in entry"));
    }
    let sel = Selector::parse(
        "base[href],script,link[href],img[src],style,meta[http-equiv],input[type=password]",
    )
    .expect("constant selector");
    let nodes = dom.select(&sel).filter(live).take(3002).collect::<Vec<_>>();
    if nodes.len() > 3000 {
        return Err(Error::Budget);
    }
    if let Some(base) = nodes
        .iter()
        .find(|e| e.value().name() == "base")
        .and_then(|e| e.attr("href"))
    {
        if !base.is_empty() {
            c.base = resolve(c.mount, &c.base, base.trim())?;
        }
    }
    let mut script = false;
    for el in nodes {
        match el.value().name() {
            "meta"
                if el
                    .attr("http-equiv")
                    .is_some_and(|v| v.eq_ignore_ascii_case("refresh")) =>
            {
                return Err(invalid("refresh or bootstrap document"))
            }
            "input" => return Err(invalid("login document")),
            "script" => {
                let typ = el.attr("type").unwrap_or("").trim().to_ascii_lowercase();
                if !matches!(
                    typ.as_str(),
                    "" | "module" | "application/javascript" | "text/javascript"
                ) || el.attr("nomodule").is_some()
                {
                    continue;
                }
                if let Some(raw) = el.attr("src") {
                    c.require_kind(raw, Kind::Script)?;
                    c.add(raw, true)?;
                    script = true;
                } else {
                    js(&el.text().collect::<String>(), c)?;
                }
            }
            "link" => {
                let rel = el.attr("rel").unwrap_or("").to_ascii_lowercase();
                let rel = rel.split_ascii_whitespace().collect::<Vec<_>>();
                let required = rel.contains(&"stylesheet")
                    && !rel.contains(&"alternate")
                    && el.attr("disabled").is_none();
                if required {
                    c.require_kind(el.attr("href").unwrap(), Kind::Style)?;
                }
                if required
                    || rel
                        .iter()
                        .any(|r| matches!(*r, "preload" | "modulepreload" | "icon"))
                {
                    c.add(el.attr("href").unwrap(), required)?;
                }
            }
            "style" => css(&el.text().collect::<String>(), c)?,
            "img" => c.add(el.attr("src").unwrap(), false)?,
            _ => {}
        }
    }
    if !script {
        return Err(invalid(
            "no external production application script in entry",
        ));
    }
    Ok(())
}
fn css(src: &str, c: &mut Collector<'_>) -> Result<()> {
    fn walk(p: &mut Parser<'_>, c: &mut Collector<'_>, depth: usize) -> Result<()> {
        if depth > 32 {
            return Err(Error::Budget);
        }
        let mut import = false;
        while let Ok(t) = p.next().cloned() {
            match t {
                Css::AtKeyword(n) if n.eq_ignore_ascii_case("import") => {
                    import = true;
                    continue;
                }
                Css::QuotedString(s) if import => c.add(&s, true)?,
                Css::UnquotedUrl(s) => c.add(&s, import)?,
                Css::Function(n) if n.eq_ignore_ascii_case("url") => {
                    let v = p
                        .parse_nested_block::<_, _, ()>(|b| {
                            Ok(b.expect_string_cloned()?.to_string())
                        })
                        .map_err(|_| invalid("nonliteral CSS URL"))?;
                    c.add(&v, import)?;
                }
                Css::CurlyBracketBlock
                | Css::SquareBracketBlock
                | Css::ParenthesisBlock
                | Css::Function(_) => {
                    p.parse_nested_block(|b| {
                        walk(b, c, depth + 1).map_err(ParseError::<Error>::custom)
                    })
                    .map_err(|_| invalid("unverified nested CSS"))?;
                }
                Css::BadUrl(_) | Css::BadString(_) => {
                    return Err(invalid("malformed CSS reference"))
                }
                _ => {}
            }
            import = false;
        }
        Ok(())
    }
    walk(&mut Parser::new(src), c, 0)
}
#[derive(Clone, Copy)]
enum Part<'a> {
    Code(&'a str),
    Literal(&'a str),
    Other,
}
fn code(p: Option<&Part<'_>>, v: &str) -> bool {
    matches!(p,Some(Part::Code(s)) if *s==v)
}
fn js(src: &str, c: &mut Collector<'_>) -> Result<()> {
    // Token spans distinguish comments, regexps, templates and quoted examples
    // from code. Keep only a rolling window; never execute modules or expressions.
    let mut recent = VecDeque::with_capacity(14);
    let mut declaration = false;
    for item in Scanner::new(src) {
        let item = item.map_err(|_| invalid("unverified JavaScript syntax"))?;
        let raw = src
            .get(item.span.start..item.span.end)
            .ok_or(invalid("invalid JavaScript span"))?;
        let part = match item.token {
            Js::Comment(_) => continue,
            Js::String(_) if raw.len() >= 2 && !raw.contains('\\') => {
                Part::Literal(&raw[1..raw.len() - 1])
            }
            Js::Keyword(_) | Js::Ident(_) | Js::Punct(_) => Part::Code(raw),
            _ => Part::Other,
        };
        let at = |n: usize| recent.len().checked_sub(n + 1).and_then(|i| recent.get(i));
        if matches!(part, Part::Code("import" | "export")) && !code(at(0), ".") {
            declaration = true;
        }
        if let Part::Literal(s) = part {
            if declaration && (code(at(0), "import") || code(at(0), "from")) {
                // A bare specifier depends on an import map; do not invent a URL.
                if s.starts_with(['.', '/']) || s.starts_with("https://") {
                    c.add(s, true)?;
                } else {
                    return Err(invalid("bare module specifier requires an import map"));
                }
                declaration = false;
            }
        }
        if matches!(part, Part::Code("(" | "." | ";")) {
            declaration = false;
        }
        if matches!(part, Part::Code("(")) && code(at(0), "import") {
            c.uncovered = true;
        }
        if matches!(part, Part::Code(")" | ",")) {
            if let Some(Part::Literal(s)) = at(0) {
                if code(at(1), "(")
                    && (code(at(2), "import")
                        || code(at(2), "importScripts")
                        || ((code(at(2), "Worker") || code(at(2), "SharedWorker"))
                            && code(at(3), "new")))
                {
                    if !code(at(2), "import")
                        || s.starts_with(['.', '/'])
                        || s.starts_with("https://")
                    {
                        c.add(s, false)?;
                    } else {
                        c.uncovered = true;
                    }
                }
            }
            // new URL('literal', import.meta.url), including nested Worker URLs.
            if matches!(part, Part::Code(")"))
                && code(at(0), "url")
                && code(at(1), ".")
                && code(at(2), "meta")
                && code(at(3), ".")
                && code(at(4), "import")
                && code(at(5), ",")
                && code(at(7), "(")
                && code(at(8), "URL")
                && code(at(9), "new")
            {
                if let Some(Part::Literal(s)) = at(6) {
                    c.add(s, false)?;
                }
            }
        }
        if recent.len() == 14 {
            recent.pop_front();
        }
        recent.push_back(part);
    }
    Ok(())
}
pub(crate) fn discover(m: &Url, u: &Url, kind: Kind, src: &str) -> Result<Dependencies> {
    if kind != Kind::Entry
        && src
            .trim_start_matches(['\u{feff}', ' ', '\n', '\r', '\t'])
            .starts_with('<')
    {
        return Err(invalid("HTML instead of frontend source"));
    }
    let mut c = Collector {
        mount: m,
        base: u.clone(),
        refs: BTreeMap::new(),
        uncovered: false,
        bytes: 0,
    };
    match kind {
        Kind::Entry => html(src, &mut c)?,
        Kind::Style => css(src, &mut c)?,
        Kind::Script => js(src, &mut c)?,
        _ => {}
    }
    Ok(Dependencies {
        base: c.base.to_string(),
        references: c
            .refs
            .into_iter()
            .map(|((literal, url), required)| Reference {
                literal,
                url,
                required,
            })
            .collect(),
        has_uncovered: c.uncovered,
    })
}
