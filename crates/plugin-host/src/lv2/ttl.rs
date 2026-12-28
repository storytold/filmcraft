//! A small Turtle reader for LV2 bundle descriptions (`manifest.ttl` and the files it points to).
//!
//! It reads the Turtle that LV2 plug-ins ship: `@prefix` / `@base` (and the SPARQL-style forms),
//! IRIs, prefixed names, `a`, string literals (short and long, with escapes, language tags and
//! `^^` datatypes), numbers, booleans, `;` and `,` lists, nested `[ … ]` blank nodes and `( … )`
//! collections. Literals keep their lexical form; the datatype is dropped. The input is
//! untrusted: a syntax error stops reading that file with an error, nesting is bounded.
//! Written from the W3C Turtle grammar.

use std::collections::HashMap;
use std::sync::Arc;

/// A node of the graph.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Node {
    Iri(String),
    Blank(u32),
    Literal(String),
}

impl Node {
    pub(crate) fn iri(&self) -> Option<&str> {
        match self {
            Node::Iri(s) => Some(s),
            _ => None,
        }
    }
    pub(crate) fn text(&self) -> Option<&str> {
        match self {
            Node::Literal(s) | Node::Iri(s) => Some(s),
            Node::Blank(_) => None,
        }
    }
    pub(crate) fn number(&self) -> Option<f64> {
        match self {
            Node::Literal(s) => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
            _ => None,
        }
    }
}

/// Triples, indexed by subject.
#[derive(Default, Debug)]
pub(crate) struct Graph {
    by_subject: HashMap<Node, Vec<(Arc<str>, Node)>>,
    next_blank: u32,
    /// Text the parser handled: every triple's (a subject again for each), the prefix namespaces
    /// and the base of each resolved reference. At most [`MAX_GRAPH_BYTES`].
    bytes: usize,
}

/// A prefix or a base makes a few input bytes a long IRI to copy, hash or keep, so the input size
/// alone bounds neither memory nor time.
const MAX_GRAPH_BYTES: usize = 64 * 1024 * 1024;

impl Graph {
    /// The objects of `subject predicate ?`, in file order.
    pub(crate) fn objects<'a>(&'a self, subject: &Node, predicate: &'a str) -> impl Iterator<Item = &'a Node> + use<'a> {
        self.by_subject.get(subject).into_iter().flatten().filter(move |(p, _)| **p == *predicate).map(|(_, o)| o)
    }
    pub(crate) fn object<'a>(&'a self, subject: &Node, predicate: &str) -> Option<&'a Node> {
        self.by_subject.get(subject)?.iter().find(|(p, _)| **p == *predicate).map(|(_, o)| o)
    }
    pub(crate) fn has(&self, subject: &Node, predicate: &str, object: &str) -> bool {
        self.by_subject.get(subject).is_some_and(|po| po.iter().any(|(p, o)| **p == *predicate && o.iri() == Some(object)))
    }
    /// The subjects with `rdf:type` `class`.
    pub(crate) fn subjects_of_type(&self, class: &str) -> Vec<Node> {
        let mut out: Vec<Node> =
            self.by_subject.iter().filter(|(_, po)| po.iter().any(|(p, o)| **p == *RDF_TYPE && o.iri() == Some(class))).map(|(s, _)| s.clone()).collect();
        out.sort_by(|a, b| a.text().cmp(&b.text()));
        out
    }
    fn add(&mut self, s: Node, p: Arc<str>, o: Node) -> Result<(), String> {
        let text = |n: &Node| n.text().map_or(0, str::len);
        // the subject is charged though stored once: finding its entry hashes all of it
        self.charge(text(&s).saturating_add(text(&o)))?;
        self.by_subject.entry(s).or_default().push((p, o));
        Ok(())
    }
    fn charge(&mut self, len: usize) -> Result<(), String> {
        self.bytes = self.bytes.saturating_add(len);
        if self.bytes > MAX_GRAPH_BYTES {
            return Err("the description is too large".into());
        }
        Ok(())
    }
    fn blank(&mut self) -> Node {
        self.next_blank += 1;
        Node::Blank(self.next_blank)
    }
}

pub(crate) const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const RDF_FIRST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
const RDF_REST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest";
const RDF_NIL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil";

/// Nesting of `[ ]` and `( )`, at most.
const MAX_DEPTH: usize = 64;

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    base: String,
    prefixes: HashMap<String, String>,
    /// Blank node labels (`_:x`) of this file.
    labels: HashMap<String, Node>,
}

/// Resolves `rel` against `base` (enough for LV2: absolute IRIs, `#frag`, network-path and
/// absolute-path references, and relative file names, with `.` and `..` segments removed).
pub(crate) fn resolve(base: &str, rel: &str) -> String {
    if let Some(c) = rel.find(':')
        && c > 0
        && rel[..c].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return rel.to_string();
    }
    if rel.is_empty() {
        return base.to_string();
    }
    if let Some(frag) = rel.strip_prefix('#') {
        let doc = base.split('#').next().unwrap_or(base);
        return format!("{doc}#{frag}");
    }
    let base = base.split('#').next().unwrap_or(base);
    // `scheme:` and `//authority` of the base, then its path
    let scheme_end = base.find(':').map_or(0, |c| c + 1);
    let (root, path) = match base[scheme_end..].strip_prefix("//") {
        Some(after) => {
            let end = scheme_end + 2 + after.find('/').unwrap_or(after.len());
            (&base[..end], &base[end..])
        }
        None => (&base[..scheme_end], &base[scheme_end..]),
    };
    if rel.starts_with("//") {
        return format!("{}{rel}", &base[..scheme_end]);
    }
    let (rel, frag) = match rel.find('#') {
        Some(i) => (&rel[..i], &rel[i..]),
        None => (rel, ""),
    };
    let merged = if rel.starts_with('/') {
        rel.to_string()
    } else {
        let dir = path.rfind('/').map_or("", |i| &path[..=i]);
        format!("{dir}{rel}")
    };
    format!("{root}{}{frag}", without_dot_segments(&merged))
}

/// RFC 3986 `remove_dot_segments`, by whole segments.
fn without_dot_segments(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').collect();
    let last = segments.len() - 1;
    for (i, seg) in segments.iter().enumerate() {
        match *seg {
            "." | ".." => {
                if *seg == ".." && out.len() > 1 {
                    out.pop();
                }
                if i == last {
                    out.push(""); // `a/.` and `a/..` keep their trailing slash
                }
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

impl Parser<'_> {
    fn err<T>(&self, what: &str) -> Result<T, String> {
        let line = self.s[..self.i.min(self.s.len())].iter().filter(|b| **b == b'\n').count() + 1;
        Err(format!("line {line}: {what}"))
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_ascii_whitespace() {
                self.i += 1;
            } else if c == b'#' {
                while let Some(c) = self.peek() {
                    self.i += 1;
                    if c == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.skip_ws();
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    /// `w` (any case) as a whole token: not the start of a longer name nor a prefixed name
    /// (`base:gain`, `true:x`).
    fn starts_with_word(&self, w: &str) -> bool {
        let rest = &self.s[self.i..];
        rest.len() >= w.len() && rest[..w.len()].eq_ignore_ascii_case(w.as_bytes()) && rest.get(w.len()).is_none_or(|c| !is_name_char(*c) && *c != b':')
    }

    fn document(&mut self, g: &mut Graph) -> Result<(), String> {
        loop {
            self.skip_ws();
            let Some(c) = self.peek() else { return Ok(()) };
            if c == b'@' {
                self.i += 1;
                if self.starts_with_word("prefix") {
                    self.i += 6;
                    self.prefix_decl(g)?;
                } else if self.starts_with_word("base") {
                    self.i += 4;
                    self.base_decl(g)?;
                } else {
                    return self.err("unknown directive");
                }
                if !self.eat(b'.') {
                    return self.err("expected `.` after a directive");
                }
            } else if self.starts_with_word("PREFIX") {
                self.i += 6;
                self.prefix_decl(g)?;
            } else if self.starts_with_word("BASE") {
                self.i += 4;
                self.base_decl(g)?;
            } else {
                self.triples(g)?;
                if !self.eat(b'.') {
                    return self.err("expected `.` after a statement");
                }
            }
        }
    }

    fn prefix_decl(&mut self, g: &mut Graph) -> Result<(), String> {
        self.skip_ws();
        let start = self.i;
        while self.peek().is_some_and(|c| c != b':' && !c.is_ascii_whitespace()) {
            self.i += 1;
        }
        let name = String::from_utf8_lossy(&self.s[start..self.i]).into_owned();
        if !self.eat(b':') {
            return self.err("expected `:` in a prefix");
        }
        self.skip_ws();
        let iri = self.iri_ref(g)?;
        // a long `@base` makes each short declaration retain a long namespace
        g.charge(name.len().saturating_add(iri.len()))?;
        self.prefixes.insert(name, iri);
        Ok(())
    }

    fn base_decl(&mut self, g: &mut Graph) -> Result<(), String> {
        self.skip_ws();
        self.base = self.iri_ref(g)?;
        Ok(())
    }

    fn iri_ref(&mut self, g: &mut Graph) -> Result<String, String> {
        if self.peek() != Some(b'<') {
            return self.err("expected an IRI");
        }
        self.i += 1;
        let mut raw: Vec<u8> = Vec::new();
        while let Some(c) = self.peek() {
            if c == b'>' {
                let raw = String::from_utf8_lossy(&raw).into_owned();
                self.i += 1;
                // resolving reads and may copy the whole base, which relative bases keep growing
                g.charge(self.base.len())?;
                return Ok(resolve(&self.base, &raw));
            }
            if c == b'\n' {
                break;
            }
            if c == b'\\' {
                // Turtle's escapes in an IRI: \uXXXX and \UXXXXXXXX (UCHAR), nothing else
                let digits = match self.s.get(self.i + 1) {
                    Some(b'u') => 4,
                    Some(b'U') => 8,
                    _ => return self.err("an invalid escape in an IRI"),
                };
                let hex = self.s.get(self.i + 2..self.i + 2 + digits).and_then(|h| std::str::from_utf8(h).ok());
                let Some(ch) = hex.filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit())).and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32)
                else {
                    return self.err("an invalid escape in an IRI");
                };
                let mut buf = [0u8; 4];
                raw.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                self.i += 2 + digits;
                continue;
            }
            raw.push(c);
            self.i += 1;
        }
        self.err("unterminated IRI")
    }

    fn triples(&mut self, g: &mut Graph) -> Result<(), String> {
        self.skip_ws();
        let subject = if self.peek() == Some(b'[') {
            let node = self.blank_property_list(g, 0)?;
            self.skip_ws();
            if matches!(self.peek(), Some(b'.')) {
                return Ok(());
            }
            node
        } else {
            self.term(g, 0)?
        };
        self.predicate_object_list(g, &subject, 0)
    }

    fn predicate_object_list(&mut self, g: &mut Graph, subject: &Node, depth: usize) -> Result<(), String> {
        loop {
            self.skip_ws();
            // `a` alone is rdf:type; `a:port` is a prefixed name
            // shared by every object of the list
            let predicate: Arc<str> = if self.peek() == Some(b'a') && self.s.get(self.i + 1).is_none_or(|c| !is_name_char(*c) && *c != b':' && *c != b'.') {
                self.i += 1;
                RDF_TYPE.into()
            } else {
                match self.term(g, depth)? {
                    Node::Iri(p) => p.into(),
                    _ => return self.err("a predicate must be an IRI"),
                }
            };
            g.charge(predicate.len())?;
            loop {
                let object = self.object(g, depth)?;
                g.add(subject.clone(), predicate.clone(), object)?;
                if !self.eat(b',') {
                    break;
                }
            }
            // `;` may repeat and may end the list
            let mut more = false;
            while self.eat(b';') {
                more = true;
            }
            self.skip_ws();
            if !more || matches!(self.peek(), Some(b'.' | b']') | None) {
                return Ok(());
            }
        }
    }

    fn object(&mut self, g: &mut Graph, depth: usize) -> Result<Node, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'[') => self.blank_property_list(g, depth + 1),
            Some(b'(') => self.collection(g, depth + 1),
            _ => self.term(g, depth),
        }
    }

    fn blank_property_list(&mut self, g: &mut Graph, depth: usize) -> Result<Node, String> {
        if depth > MAX_DEPTH {
            return self.err("nested too deeply");
        }
        self.i += 1; // [
        let node = g.blank();
        self.skip_ws();
        if self.eat(b']') {
            return Ok(node);
        }
        self.predicate_object_list(g, &node, depth)?;
        if !self.eat(b']') {
            return self.err("expected `]`");
        }
        Ok(node)
    }

    fn collection(&mut self, g: &mut Graph, depth: usize) -> Result<Node, String> {
        if depth > MAX_DEPTH {
            return self.err("nested too deeply");
        }
        self.i += 1; // (
        let mut items = Vec::new();
        while !self.eat(b')') {
            if self.peek().is_none() {
                return self.err("unterminated collection");
            }
            items.push(self.object(g, depth)?);
        }
        let mut list = Node::Iri(RDF_NIL.to_string());
        for item in items.into_iter().rev() {
            let cell = g.blank();
            g.add(cell.clone(), RDF_FIRST.into(), item)?;
            g.add(cell.clone(), RDF_REST.into(), list)?;
            list = cell;
        }
        Ok(list)
    }

    /// An IRI, prefixed name, blank node label, literal, number or boolean.
    fn term(&mut self, g: &mut Graph, _depth: usize) -> Result<Node, String> {
        self.skip_ws();
        match self.peek() {
            None => self.err("unexpected end"),
            Some(b'<') => Ok(Node::Iri(self.iri_ref(g)?)),
            Some(b'"' | b'\'') => self.literal(g),
            Some(c) if c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.') && self.digit_follows(self.i + 1, c != b'.') => Ok(self.number()),
            Some(b'_') if self.s.get(self.i + 1) == Some(&b':') => {
                self.i += 2;
                let name = self.name();
                Ok(self.labels.entry(name).or_insert_with(|| g.blank()).clone())
            }
            Some(_) => {
                // the boolean keywords are lower case
                let exact = |s: &Self, w: &str| s.starts_with_word(w) && s.s[s.i..].starts_with(w.as_bytes());
                if exact(self, "true") || exact(self, "false") {
                    let t = exact(self, "true");
                    self.i += if t { 4 } else { 5 };
                    return Ok(Node::Literal(if t { "true" } else { "false" }.into()));
                }
                let prefix = self.name();
                if self.peek() != Some(b':') {
                    return self.err("expected a term");
                }
                self.i += 1;
                let local = self.local_name();
                let Some(ns) = self.prefixes.get(&prefix) else { return self.err(&format!("unknown prefix `{prefix}:`")) };
                Ok(Node::Iri(format!("{ns}{local}")))
            }
        }
    }

    /// A prefix or blank-node label: name characters, with `.` inside (`fx.v1`) but not last (a
    /// final `.` ends the statement).
    fn name(&mut self) -> String {
        let start = self.i;
        while self.peek().is_some_and(|c| is_name_char(c) || (c == b'.' && self.s.get(self.i + 1).is_some_and(|n| is_name_char(*n)))) {
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[start..self.i]).into_owned()
    }

    /// A prefixed name's local part: name characters, `:`, escapes and `%xx`; a final `.` ends the statement.
    fn local_name(&mut self) -> String {
        let mut out = Vec::new();
        while let Some(c) = self.peek() {
            if c == b'\\'
                && let Some(n) = self.s.get(self.i + 1)
            {
                out.push(*n);
                self.i += 2;
                continue;
            }
            let continues = is_name_char(c) || c == b':' || c == b'%' || (c == b'.' && self.s.get(self.i + 1).is_some_and(|n| is_name_char(*n) || *n == b':'));
            if !continues {
                break;
            }
            out.push(c);
            self.i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Whether a number's digits start at `at`: a digit, or (after a sign, when `point` allows)
    /// a decimal point and a digit (`-.5`).
    fn digit_follows(&self, at: usize, point: bool) -> bool {
        match self.s.get(at) {
            Some(d) if d.is_ascii_digit() => true,
            Some(b'.') => point && self.s.get(at + 1).is_some_and(u8::is_ascii_digit),
            _ => false,
        }
    }

    fn number(&mut self) -> Node {
        let start = self.i;
        let at = |s: &Self, k: usize| s.s.get(s.i + k).copied();
        // a point belongs to the number before a digit, or before an exponent (`1.e-3`); otherwise
        // it ends the statement
        let exponent_after_point = |s: &Self| matches!(at(s, 1), Some(b'e' | b'E')) && at(s, 2).is_some_and(|c| c.is_ascii_digit() || matches!(c, b'+' | b'-'));
        while self.peek().is_some_and(|c| c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'e' | b'E'))
            || (self.peek() == Some(b'.') && (at(self, 1).is_some_and(|c| c.is_ascii_digit()) || exponent_after_point(self)))
        {
            self.i += 1;
        }
        Node::Literal(String::from_utf8_lossy(&self.s[start..self.i]).into_owned())
    }

    fn literal(&mut self, g: &mut Graph) -> Result<Node, String> {
        let quote = self.s[self.i];
        let long = self.s.get(self.i..self.i + 3) == Some(&[quote, quote, quote]);
        self.i += if long { 3 } else { 1 };
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(c) = self.peek() else { return self.err("unterminated string") };
            if long && self.s.get(self.i..self.i + 3) == Some(&[quote, quote, quote]) {
                self.i += 3;
                break;
            }
            if !long && c == quote {
                self.i += 1;
                break;
            }
            if !long && c == b'\n' {
                return self.err("line break in a string");
            }
            if c == b'\\' {
                let e = self.s.get(self.i + 1).copied().unwrap_or(b'\\');
                self.i += 2;
                match e {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'u' | b'U' => {
                        let n = if e == b'u' { 4 } else { 8 };
                        let hex = self.s.get(self.i..self.i + n).map(|h| String::from_utf8_lossy(h).into_owned()).unwrap_or_default();
                        self.i += n;
                        let ch = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32).unwrap_or('\u{FFFD}');
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                    other => out.push(other),
                }
                continue;
            }
            out.push(c);
            self.i += 1;
        }
        // language tag or datatype (dropped), which white space may set apart
        self.skip_ws();
        if self.peek() == Some(b'@') {
            self.i += 1;
            while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == b'-') {
                self.i += 1;
            }
        } else if self.s.get(self.i..self.i + 2) == Some(b"^^") {
            self.i += 2;
            self.skip_ws();
            if self.peek() == Some(b'<') {
                self.iri_ref(g)?;
            } else {
                self.name();
                if self.peek() == Some(b':') {
                    self.i += 1;
                    self.local_name();
                }
            }
        }
        Ok(Node::Literal(String::from_utf8_lossy(&out).into_owned()))
    }
}

fn is_name_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-') || c >= 0x80
}

/// Reads one Turtle document into `g`; relative IRIs resolve against `base` (the file's URI).
pub(crate) fn parse_into(g: &mut Graph, text: &str, base: &str) -> Result<(), String> {
    let mut p = Parser { s: text.as_bytes(), i: 0, base: base.to_string(), prefixes: HashMap::new(), labels: HashMap::new() };
    p.document(g)
}

/// Decodes `%xx` escapes (LV2 binaries are named by IRI: `<Officina%20Drive.so>`).
pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
        @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
        @prefix plug: <urn:test:gain:> .\n\
        # a comment\n\
        plug:level a lv2:Parameter ; rdfs:label \"Level \\\"dB\\\"\" ;\n\
        \tlv2:default -6 ; lv2:minimum -24.5 ; lv2:maximum 12\t ;\n\
        \tlv2:scalePoint [ rdfs:label \"Off\" ; <http://www.w3.org/1999/02/22-rdf-syntax-ns#value> 0 ; ], [ rdfs:label \"On\"@en ] .\n\
        <urn:test:gain> a lv2:Plugin ; lv2:binary <Test%20Gain.so> ; lv2:port [ lv2:index 0 ; lv2:symbol \"in\"^^<http://www.w3.org/2001/XMLSchema#string> ] , [ lv2:index 1 ] ;\n\
        lv2:extra ( 1 2 ) ; lv2:flag true .\n";

    #[test]
    fn a_prefix_with_a_dot_inside_is_one_name() {
        let mut g = Graph::default();
        parse_into(&mut g, "@prefix fx.v1: <urn:fx:> .\nfx.v1:gain <urn:p> 1 .\n_:b.1 <urn:p> 2 .\n", "file:///x.ttl").unwrap();
        assert_eq!(g.object(&Node::Iri("urn:fx:gain".into()), "urn:p").and_then(Node::number), Some(1.0));
    }

    #[test]
    fn an_iri_with_unicode_escapes_is_decoded_and_a_bad_escape_refused() {
        let mut g = Graph::default();
        parse_into(&mut g, "<urn:s> <urn:p> <\\u0064sp.ttl> , <\\U00000067ain\\u00e9> .\n", "file:///b/manifest.ttl").unwrap();
        let got: Vec<_> = g.objects(&Node::Iri("urn:s".into()), "urn:p").filter_map(Node::iri).collect();
        assert_eq!(got, ["file:///b/dsp.ttl", "file:///b/gainé"]);
        for bad in ["<urn:s> <urn:p> <\\x41> .\n", "<urn:s> <urn:p> <\\u00g1> .\n", "<urn:s> <urn:p> <\\u12> .\n", "<urn:s> <urn:p> <\\UFFFFFFFF> .\n"] {
            assert!(parse_into(&mut Graph::default(), bad, "file:///b/manifest.ttl").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn references_resolve_as_turtle_resolves_them() {
        let base = "file:///tmp/Gain.lv2/manifest.ttl";
        assert_eq!(resolve(base, "dsp.ttl"), "file:///tmp/Gain.lv2/dsp.ttl");
        assert_eq!(resolve(base, "/tmp/Gain.lv2/dsp.ttl"), "file:///tmp/Gain.lv2/dsp.ttl");
        assert_eq!(resolve(base, "./sub/../dsp.ttl"), "file:///tmp/Gain.lv2/dsp.ttl");
        assert_eq!(resolve(base, "../Other.lv2/x.ttl#p"), "file:///tmp/Other.lv2/x.ttl#p");
        assert_eq!(resolve(base, "#gain"), "file:///tmp/Gain.lv2/manifest.ttl#gain");
        assert_eq!(resolve(base, "urn:x:y"), "urn:x:y");
        assert_eq!(resolve("http://h.example/a/b", "//other.example/c"), "http://other.example/c");
        assert_eq!(resolve("http://h.example/a/b", "/c"), "http://h.example/c");
    }

    #[test]
    fn reads_the_turtle_lv2_bundles_use() {
        let mut g = Graph::default();
        parse_into(&mut g, DOC, "file:///b/x.lv2/dsp.ttl").unwrap();
        let level = Node::Iri("urn:test:gain:level".into());
        assert!(g.has(&level, RDF_TYPE, "http://lv2plug.in/ns/lv2core#Parameter"));
        assert_eq!(g.object(&level, "http://www.w3.org/2000/01/rdf-schema#label").and_then(Node::text), Some("Level \"dB\""));
        assert!(g.object(&level, "http://lv2plug.in/ns/lv2core#minimum").and_then(Node::number).is_some_and(|v| v < -24.0));
        assert_eq!(g.objects(&level, "http://lv2plug.in/ns/lv2core#scalePoint").count(), 2);
        let plugin = Node::Iri("urn:test:gain".into());
        let binary = g.object(&plugin, "http://lv2plug.in/ns/lv2core#binary").and_then(Node::iri).unwrap();
        assert_eq!(percent_decode(binary), "file:///b/x.lv2/Test Gain.so");
        assert_eq!(g.objects(&plugin, "http://lv2plug.in/ns/lv2core#port").count(), 2);
    }

    #[test]
    fn signed_decimals_without_a_leading_zero_are_numbers() {
        let mut g = Graph::default();
        parse_into(&mut g, "<urn:a> <urn:min> -.5 ; <urn:max> +.25 ; <urn:half> .5 .", "file:///b/x.lv2/dsp.ttl").unwrap();
        let a = Node::Iri("urn:a".into());
        let num = |p: &str| g.object(&a, p).and_then(Node::number);
        assert_eq!((num("urn:min"), num("urn:max"), num("urn:half")), (Some(-0.5), Some(0.25), Some(0.5)));
    }

    #[test]
    fn a_alone_is_rdf_type_and_prefixed_names_starting_with_a_are_names() {
        let mut g = Graph::default();
        parse_into(&mut g, "@prefix a: <urn:a#> .\n<urn:s> a <urn:T> ; a:port 1.e-3 ; a:n 2 .", "file:///b/x.lv2/dsp.ttl").unwrap();
        let s = Node::Iri("urn:s".into());
        assert!(g.has(&s, RDF_TYPE, "urn:T"));
        assert_eq!(g.object(&s, "urn:a#port").and_then(Node::number), Some(0.001));
        assert_eq!(g.object(&s, "urn:a#n").and_then(Node::number), Some(2.0), "a point after a number still ends the statement");
    }

    #[test]
    fn keywords_are_whole_tokens_not_the_prefix_of_a_name() {
        let mut g = Graph::default();
        parse_into(&mut g, "@prefix base: <urn:p:> .\n@prefix true: <urn:t:> .\nbase:gain <urn:p> true:x , true .", "file:///b/x.lv2/dsp.ttl").unwrap();
        let s = Node::Iri("urn:p:gain".into());
        let objects: Vec<_> = g.objects(&s, "urn:p").collect();
        assert_eq!(objects, vec![&Node::Iri("urn:t:x".into()), &Node::Literal("true".into())]);
    }

    #[test]
    fn a_literal_suffix_may_be_set_apart_by_white_space() {
        let mut g = Graph::default();
        let text = "@prefix x: <urn:x:> .\n<urn:s> <urn:p> \"a\" ^^ x:string , \"b\"^^ x:string , \"c\" ^^\n<urn:t> , \"d\" @en , \"e\" .";
        parse_into(&mut g, text, "file:///").unwrap();
        let got: Vec<_> = g.objects(&Node::Iri("urn:s".into()), "urn:p").filter_map(Node::text).collect();
        assert_eq!(got, ["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn the_objects_of_a_list_share_their_predicate() {
        let mut g = Graph::default();
        parse_into(&mut g, "<urn:s> <urn:p> 1 , 2 , 3 .", "file:///").unwrap();
        let triples = &g.by_subject[&Node::Iri("urn:s".into())];
        assert_eq!(triples.len(), 3);
        assert!(triples.iter().all(|(p, _)| Arc::ptr_eq(p, &triples[0].0)));
    }

    #[test]
    fn prefixes_of_a_long_base_cannot_grow_without_bound() {
        let doc = |base: usize| {
            let prefixes: String = (0..1024).map(|i| format!("@prefix p{i}: <x> .\n")).collect();
            format!("@base <urn:/{}/> .\n{prefixes}", "n".repeat(base))
        };
        assert!(parse_into(&mut Graph::default(), &doc(1 << 17), "file:///").is_err());
        assert!(parse_into(&mut Graph::default(), &doc(16), "file:///").is_ok());
    }

    #[test]
    fn prefixed_names_cannot_grow_the_graph_without_bound() {
        let prefix = format!("@prefix x: <urn:{}> .\n", "n".repeat(1 << 16));
        for body in [
            format!("<urn:s> <urn:p> x:a{} .", " , x:a".repeat(1100)),
            format!("<urn:s> {} .", "x:p 1 ; ".repeat(1100)),
            "x:s <urn:p> 1 .\n".to_owned() + &(0..1100).map(|i| format!("x:s{i} <urn:p> 1 .\n")).collect::<String>(),
            // a long subject is work again for every object and every statement, stored once
            format!("x:s <urn:p> 1{} .", " , 1".repeat(1100)),
            "x:s <urn:p> 1 .\n".repeat(1100),
        ] {
            assert!(parse_into(&mut Graph::default(), &format!("{prefix}{body}"), "file:///").is_err());
        }
    }

    /// Every reference resolved against a long base copies it, though the graph may keep nothing.
    #[test]
    fn references_against_a_long_base_cannot_cost_without_bound() {
        let base = format!("@base <urn:/{}/> .\n", "n".repeat(1 << 16));
        for more in ["@base <x/> .\n", "BASE <x>\n", "<urn:s> <urn:p> \"a\"^^<x> .\n"] {
            assert!(parse_into(&mut Graph::default(), &format!("{base}{}", more.repeat(1100)), "file:///").is_err(), "{more}");
            assert!(parse_into(&mut Graph::default(), &format!("{base}{}", more.repeat(10)), "file:///").is_ok(), "{more}");
        }
    }

    #[test]
    fn broken_input_is_an_error_not_a_panic() {
        for text in ["<a> <b> \"open", "@prefix x <y> .", "x:y <b> <c> .", "<a> <b> [ [ [", "<a", "\"\\u12"] {
            let mut g = Graph::default();
            assert!(parse_into(&mut g, text, "file:///").is_err(), "{text}");
        }
        let deep = format!("<a> <b> {} .", "[ <p> ".repeat(200));
        assert!(parse_into(&mut Graph::default(), &deep, "file:///").is_err());
    }
}
