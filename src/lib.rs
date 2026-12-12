//! MyBatis Helper for OpenIDEA: a mapper interface (`com.acme.UserMapper`)
//! and the XML with `<mapper namespace="com.acme.UserMapper">` point at each
//! other: gutter arrows and Go to Definition on the namespace, methods and
//! statement ids, plus `resultMap` / `extends` / `<include refid>` targets,
//! completion of statement ids, `<sql>` ids and `#{parameters}`.
//!
//! Ordinary classes calling statements by name (`getSqlSession().selectList(
//! "com.acme.UserMapper.findById", params)`) get the same navigation: the
//! string literal jumps to the XML statement's `id` and its line gets a gutter
//! arrow. See `parse_calls` and `call_links`.
//!
//! Typed statement calls get it too, without the string: `userMapper.findById(
//! id)` in a service jumps from the method name straight to the XML statement
//! — the receiver's declared type in the same file (a field, a parameter or a
//! local) names the mapper interface, no detour through Mapper.java. See
//! `call_sites` and `call_site_links`.

use openidea_plugin::indexing::{Anchor as IndexAnchor, Document as IndexedDocument, DocumentIndexer, Edges};
use openidea_plugin::providers::{CompletionItem, CompletionKind, Document, LineMarker, Providers};
use openidea_plugin::search::{SearchItem, SearchPage, SearchProvider, SearchTarget};
use openidea_plugin::text::{offset, position};
use openidea_plugin::{
    Context, Error, Event, EventKind, Invocation, Location, Plugin, Position, Project, Range, TextQuery,
    host, register_plugin,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

mod kotlin;

/// How long a namespace without an XML file is not looked up again.
const INDEX_TTL: Duration = Duration::from_secs(30);
/// The storage keys of the persisted index and of the clean-exit marker (see
/// [`Navigator::deactivate`]).
const INDEX_KEY: &str = "xml-index-1";
const CLEAN_KEY: &str = "clean-exit";
/// Lookups kept per project before the expired ones are dropped.
const MAX_INDEXED: usize = 1024;
/// Other mappers one file's references are looked up in (each is a search).
const MAX_OTHER_MAPPERS: usize = 32;
/// Files declaring one namespace that are tried (normally one; a generator's
/// `mapper/` + hand-written `mapper/extend/` split makes several).
const MAX_MAPPERS: u32 = 64;
/// Distinct namespaces one editor call may resolve from scratch (each may
/// search the project); the rest wait for the next call, which finds the
/// earlier ones cached. Keeps `line_markers`/`definition` inside their
/// deadline on files calling many mappers of a large project.
const MAX_CALL_LOOKUPS: usize = 8;
/// Mapper XMLs kept parsed at once (each holds its statements and ranges).
/// A session touching more XMLs than this starts over, so the memory stays
/// bounded; the next read parses the file again.
const MAX_PARSED: usize = 256;
/// Java types one file's `type=` references are looked up from scratch (each
/// is a project search); the rest miss until a later call, which finds the
/// earlier ones cached.
const MAX_TYPES: usize = 16;
/// Package prefixes the JDK (and Kotlin) runtime owns: a dotted type name
/// under one of them (`parameterType="java.util.HashMap"`) resolves from the
/// classpath at runtime and can have no project source to navigate to, so it
/// is skipped before any search — and never spends the bare-name budget a
/// following project class still needs. Each prefix ends in `.`, so
/// `com.sunyard` does not read as `com.sun`.
const JDK_PACKAGES: [&str; 10] = [
    "java.", "javax.", "jdk.", "sun.", "com.sun.", "org.w3c.", "org.xml.", "org.ietf.", "org.omg.", "kotlin.",
];
const STATEMENTS: [&str; 4] = ["select", "insert", "update", "delete"];

/// The index-key prefix of a statement call by method name on a receiver whose
/// declared type is a simple name: `userMapper.findById(id)` in a service
/// publishes `tstmt:UserMapper.findById#` (the receiver's type as written, no
/// package), and the mapper XML's statement defines the same key — the file
/// holding the call cannot know the interface's package, so the key is under
/// the simple name both sides agree on. A dotted receiver type publishes the
/// full `stmt:` key instead. The `t` distinguishes them from the string-call
/// keys a class may also publish for the same statement.
const TYPED_STMT_PREFIX: &str = "tstmt:";

/// Typed call sites one editor call may resolve from scratch (each may look up
/// the receiver's type file, read and parse it). Like [`MAX_CALL_LOOKUPS`] but
/// for `call_site_links`: a service injecting dozens of mappers resolves the
/// first few per call, the rest on the next one (which finds these cached).
const MAX_CALL_SITES: usize = 16;

/// A named thing and where its name is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    pub name: String,
    pub range: Range,
}

/// A mapper XML file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MapperXml {
    /// `<mapper namespace="…">` (the value's range).
    pub namespace: Option<Named>,
    /// `<select|insert|update|delete id="…">` (the id value's range).
    pub statements: Vec<Named>,
    /// `<resultMap id="…">` (the id value's range).
    pub result_maps: Vec<Named>,
    /// `<sql id="…">` (the id value's range).
    pub sql_fragments: Vec<Named>,
    /// `resultMap="…"` values (on statements, associations, collections…).
    pub result_map_refs: Vec<Named>,
    /// `extends="…"` values on `<resultMap>`.
    pub extends_refs: Vec<Named>,
    /// `<include refid="…">` values.
    pub include_refs: Vec<Named>,
    /// Java type names of `resultType="…"`, `parameterType="…"`,
    /// `<resultMap type="…">`, `javaType="…"` and `ofType="…"` — references
    /// to a class the Java side defines (`type:{fqn}#` keys).
    pub type_refs: Vec<Named>,
    /// `property="…"` values on `<id>`, `<result>`, `<association>`,
    /// `<collection>`, `<arg>`, `<idArg>` — references to a field or getter
    /// of their resultMap's type.
    pub properties: Vec<Named>,
    /// The enclosing resultMap/statement's type for each entry of
    /// `properties` — parallel lengths; `None` when no enclosing tag named a
    /// type (the property then resolves by name alone, if at all).
    pub property_owners: Vec<Option<String>>,
    /// Nested statement calls: `select="…"` on `<association>` /
    /// `<collection>` — a `namespace.id` or bare id naming another statement.
    pub select_refs: Vec<Named>,
    /// `<if test>`, `<when test>` and `<bind value>` OGNL expressions, and
    /// `<foreach collection>`: references to properties of the statement's
    /// parameter type (the first segment of a dotted path). The owner of each
    /// entry is the last type named before it, like `property_owners`.
    pub ognl_refs: Vec<Named>,
    /// The enclosing resultMap/statement's type for each entry of
    /// `ognl_refs` — parallel lengths; `None` when no enclosing tag named a
    /// type.
    pub ognl_owners: Vec<Option<String>>,
}

/// Which id list an `anchor_target` reference names: `<resultMap id>`,
/// `<sql id>` or a statement's `<select|insert|update|delete id>`.
#[derive(Clone, Copy)]
enum Family {
    ResultMap,
    Sql,
    Statement,
}

/// A method parameter: its effective name (`@Param("…")` wins) and where that
/// name is written (the `@Param("…")` string, or the parameter itself).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub range: Range,
}

/// `#{…}` / `${…}` inside one method's `@Select`/`@Insert`/`@Update`/`@Delete`
/// SQL strings: `method` indexes `MapperInterface::methods`, `strings` covers
/// the SQL string literals, each `Named` in `params` covers one whole `#{…}` /
/// `${…}` match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnotationSql {
    pub method: usize,
    pub strings: Vec<Range>,
    pub params: Vec<Named>,
}

/// `@ResultMap("…")` on one method: `method` indexes `MapperInterface::methods`,
/// `name` covers the id string (quotes excluded).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultMapRef {
    pub method: usize,
    pub name: Named,
}

/// A mapper interface (Java or Kotlin).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MapperInterface {
    /// Fully qualified name.
    pub name: Option<String>,
    /// The interface's own name (for `<mapper namespace>` targets).
    pub decl: Option<Named>,
    pub methods: Vec<(Named, Vec<Param>)>,
    pub annotation_sql: Vec<AnnotationSql>,
    pub result_refs: Vec<ResultMapRef>,
    /// `@Results(id = "…")` definitions: method index and the id string.
    pub result_ids: Vec<(usize, Named)>,
}

/// Positions of many byte offsets in one text, asked in about increasing
/// order: each one scans only from the offset asked before it, so a file with
/// many names costs about one pass, not one pass per name.
struct Positions<'a> {
    text: &'a str,
    at: usize,
    pos: Position,
}

fn utf16_len(s: &str) -> u32 {
    s.chars().map(|c| c.len_utf16() as u32).sum()
}

impl<'a> Positions<'a> {
    fn new(text: &'a str) -> Self {
        Positions { text, at: 0, pos: Position::new(0, 0) }
    }

    fn of(&mut self, at: usize) -> Position {
        let at = at.min(self.text.len());
        if at >= self.at {
            for c in self.text[self.at..at].chars() {
                if c == '\n' {
                    self.pos = Position::new(self.pos.line + 1, 0);
                } else {
                    self.pos.character += c.len_utf16() as u32;
                }
            }
        } else {
            let back = &self.text[at..self.at];
            match back.matches('\n').count() as u32 {
                0 => self.pos.character -= utf16_len(back),
                lines => {
                    let line_start = self.text[..at].rfind('\n').map_or(0, |i| i + 1);
                    self.pos = Position::new(self.pos.line - lines, utf16_len(&self.text[line_start..at]));
                }
            }
        }
        self.at = at;
        self.pos
    }

    fn range(&mut self, start: usize, end: usize) -> Range {
        Range::new(self.of(start), self.of(end))
    }
}

/// Where a completion that replaces `typed` (just before `at`, on its line) starts.
fn replace_start(at: Position, typed: &str) -> Option<Position> {
    if typed.contains('\n') {
        return None;
    }
    Some(Position::new(at.line, at.character.checked_sub(utf16_len(typed))?))
}

pub fn parse_xml(text: &str) -> MapperXml {
    let mut out = MapperXml::default();
    let mut positions = Positions::new(text);
    let mut at = 0;
    // The type the `property="…"` and OGNL attributes of the tags now being
    // scanned belong to: the last `<resultMap type="…">` seen (properties
    // belong to the resultMap's class), updated as the scan walks the file.
    // An OGNL expression's properties belong to the statement's
    // `parameterType`, which usually is the same class; when no type is known
    // the owner is `None` and the property resolves by name alone.
    let mut owner: Option<String> = None;
    while let Some(i) = text[at..].find('<') {
        let start = at + i + 1;
        at = start;
        let name: String = text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        // `<` cannot appear inside an attribute value, so a tag without its
        // `>` ends at the next `<`: no tag is searched past the next one.
        let tag_end = text[start..].find(['<', '>']).map_or(text.len(), |i| start + i);
        let tag = &text[start..tag_end];
        let mut named = |attr_name: &str| -> Option<Named> {
            // `id="x"` but also `id ="x"` / `id= "x"`: whitespace around the `=`
            // is legal XML, and hand-written mappers use it. The name must be
            // the whole attribute name (`resultMap` does not match
            // `xresultMap`), so a candidate needs a non-name char before it.
            let bytes = tag.as_bytes();
            let name_like = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c == b':';
            let mut from = 0;
            loop {
                let mut i = from + tag[from..].find(attr_name)?;
                let starts_name = i == 0 || !name_like(bytes[i - 1]);
                i += attr_name.len();
                let after_name = i == bytes.len() || !name_like(bytes[i]);
                if !starts_name || !after_name {
                    from += 1;
                    continue;
                }
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if bytes.get(i) != Some(&b'=') {
                    from = i;
                    continue;
                }
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let q = *bytes.get(i).filter(|c| matches!(c, b'"' | b'\''))?;
                i += 1;
                let j = tag[i..].find(q as char)? + i;
                break Some(Named { name: tag[i..j].to_owned(), range: positions.range(start + i, start + j) });
            }
        };
        if name == "mapper" {
            out.namespace = named("namespace");
        } else if STATEMENTS.contains(&name.as_str()) {
            if let Some(id) = named("id") {
                out.statements.push(id);
            }
            if let Some(r) = named("resultMap") {
                out.result_map_refs.push(r);
            }
            if let Some(t) = named("resultType").or_else(|| named("parameterType")) {
                out.type_refs.push(t.clone());
                owner = Some(t.name);
            }
        } else if name == "resultMap" {
            if let Some(id) = named("id") {
                out.result_maps.push(id);
            }
            if let Some(r) = named("extends") {
                out.extends_refs.push(r);
            }
            if let Some(r) = named("resultMap") {
                // `<association resultMap="…">` and friends nest inside resultMaps.
                out.result_map_refs.push(r);
            }
            if let Some(t) = named("type") {
                out.type_refs.push(t.clone());
                owner = Some(t.name);
            }
        } else if name == "association" || name == "collection" || name == "case" {
            if let Some(r) = named("resultMap") {
                out.result_map_refs.push(r);
            }
            // The tag's own `property` names a field of the *enclosing* type
            // (`<collection property="items">` sets `Order.items`), so it is
            // captured before the tag's `ofType`/`javaType` re-owns below.
            if let Some(p) = named("property") {
                out.properties.push(p);
                out.property_owners.push(owner.clone());
            }
            if let Some(t) = named("ofType").or_else(|| named("javaType")) {
                out.type_refs.push(t.clone());
                // A nested collection's items are of the ofType class: its
                // own `property="…"` values (on `<result>` children) name
                // fields of *that* class, not the outer resultMap's.
                owner = Some(t.name);
            }
            if let Some(s) = named("select") {
                out.select_refs.push(s);
            }
        } else if name == "id" || name == "result" || name == "arg" || name == "idArg" {
            if let Some(p) = named("property") {
                out.properties.push(p);
                out.property_owners.push(owner.clone());
            }
        } else if name == "if" || name == "when" || name == "bind" {
            if let Some(e) = named("test").or_else(|| named("value")) {
                out.ognl_refs.push(e);
                out.ognl_owners.push(owner.clone());
            }
        } else if name == "foreach" {
            if let Some(c) = named("collection") {
                out.ognl_refs.push(c);
                out.ognl_owners.push(owner.clone());
            }
        } else if name == "sql" {
            if let Some(id) = named("id") {
                out.sql_fragments.push(id);
            }
        } else if name == "include"
            && let Some(r) = named("refid")
        {
            out.include_refs.push(r);
        }
    }
    out
}

fn ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The index just past the string or char literal opening at `bytes[i]`.
fn skip_string(bytes: &[u8], mut i: usize) -> usize {
    let quote = bytes[i];
    i += 1;
    while i < bytes.len() {
        match bytes[i] {
            // Java string/char literals cannot span lines; an unterminated
            // quote ends at the newline so one broken line cannot swallow
            // the rest of the file (e.g. `@ResultMap("` while typing).
            b'\n' | b'\r' => return i,
            b'\\' => i += 2,
            b if b == quote => return i + 1,
            _ => i += 1,
        }
    }
    // A `\` as the last byte steps past the end.
    i.min(bytes.len())
}

/// The index just past the `//…` or `/*…*/` comment opening at `bytes[i]`.
fn skip_comment(bytes: &[u8], mut i: usize) -> usize {
    if bytes.get(i + 1) == Some(&b'/') {
        bytes[i + 2..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |n| i + 2 + n)
    } else {
        i += 2;
        while i + 1 < bytes.len() && (bytes[i] != b'*' || bytes[i + 1] != b'/') {
            i += 1;
        }
        (i + 2).min(bytes.len())
    }
}

/// A method declaration in a fragment of an interface's body: the name's byte
/// range and its parameter list's `(` and `)` (offsets in the fragment).
#[derive(Debug, PartialEq, Eq)]
struct Declaration {
    name: (usize, usize),
    parens: (usize, usize),
}

/// The method declaration in `stmt`, skipping comments, strings and annotations
/// on the way: an annotation's arguments nest parentheses and may hold strings
/// and comments, so the name is the identifier before the first `(` left over —
/// `@Select("…") User find(…)` names `find`, not `Select`. Anything past that
/// `(` (where `@Param(…)` lives) only matters for its matching `)`, so it never
/// confuses the scan.
fn scan_declaration(stmt: &str) -> Option<Declaration> {
    let bytes = stmt.as_bytes();
    let mut i = 0;
    let mut nested = 0usize; // paren depth inside an annotation's arguments
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(bytes, i),
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'@' if nested == 0 => {
                // The annotation's qualified name, then (optionally) its arguments.
                i += 1;
                while i < bytes.len() && (ident(bytes[i] as char) || bytes[i] == b'.') {
                    i += 1;
                }
                let mut j = i;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'(') {
                    nested = 1;
                    i = j + 1;
                }
            }
            b'(' if nested > 0 => {
                nested += 1;
                i += 1;
            }
            b')' if nested > 0 => {
                nested -= 1;
                i += 1;
            }
            b'(' => {
                let before = stmt[..i].trim_end();
                let start = before.char_indices().rev().find(|&(_, c)| !ident(c)).map_or(0, |(p, c)| p + c.len_utf8());
                if start == before.len() {
                    return None;
                }
                // The matching `)`, minding strings and nested parens.
                let (mut close, mut depth) = (i + 1, 1usize);
                while close < bytes.len() {
                    match bytes[close] {
                        b'"' | b'\'' => close = skip_string(bytes, close),
                        b'/' if matches!(bytes.get(close + 1), Some(b'/' | b'*')) => close = skip_comment(bytes, close),
                        b'(' => {
                            depth += 1;
                            close += 1;
                        }
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                return Some(Declaration { name: (start, before.len()), parens: (i, close) });
                            }
                            close += 1;
                        }
                        _ => close += 1,
                    }
                }
                return None; // an unterminated parameter list is no declaration
            }
            _ => i += 1,
        }
    }
    None
}

/// The trailing identifier in `part` (byte offsets in `part`), or `None`.
/// Char-based so a multibyte identifier never splits a code point.
fn last_ident(part: &str) -> Option<(String, usize, usize)> {
    let chars: Vec<(usize, char)> = part.char_indices().collect();
    let mut end = chars.len();
    while end > 0 && !ident(chars[end - 1].1) {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    let mut start = end;
    while start > 0 && ident(chars[start - 1].1) {
        start -= 1;
    }
    let (s, _) = chars[start];
    let (e, c) = chars[end - 1];
    Some((part[s..e + c.len_utf8()].to_owned(), s, e + c.len_utf8()))
}

/// The parameter names in a declaration's parameter list, with byte offsets in
/// `list`: `@Param("…")` wins (its string, quotes excluded), otherwise the
/// parameter's last identifier. Split at commas outside nested parens, braces,
/// brackets and strings, so `@Size(min = 1, max = 5) String n` stays one
/// parameter and a `@Param("a,b")` keeps its whole name.
fn params_of(list: &str) -> Vec<(String, usize, usize)> {
    let bytes = list.as_bytes();
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(bytes, i),
            b'(' | b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b')' | b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b',' if depth == 0 => {
                parts.push((start, i));
                start = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    parts.push((start, list.len()));
    parts
        .into_iter()
        .filter_map(|(s, e)| {
            let p = &list[s..e];
            // `@Param("id") long id` → the @Param name wins.
            if let Some(q) = p.find("@Param(\"") {
                let name_start = q + 8;
                let name: String = p[name_start..].chars().take_while(|&c| c != '"').collect();
                if !name.is_empty() {
                    return Some((name.clone(), s + name_start, s + name_start + name.len()));
                }
                return None;
            }
            last_ident(p).map(|(name, ps, pe)| (name, s + ps, s + pe))
        })
        .collect()
}

/// `(name, match start, match end)` of each `#{…}` / `${…}` in SQL text
/// (offsets in `sql`); the name stops at `,`, `}` or whitespace, so
/// `#{id, jdbcType=INTEGER}` names `id`. The match covers the closing `}`
/// when present.
fn sql_params(sql: &str) -> Vec<(String, usize, usize)> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if (bytes[i] == b'#' || bytes[i] == b'$') && bytes[i + 1] == b'{' {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] != b'}' && bytes[j] != b',' && !bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j > i + 2 {
                let end = if bytes.get(j) == Some(&b'}') { j + 1 } else { j };
                out.push((sql[i + 2..j].to_owned(), i, end));
            }
            i = j.max(i + 2);
        } else {
            i += 1;
        }
    }
    out
}

const SQL_ANNOTATIONS: [&str; 4] = ["Select", "Insert", "Update", "Delete"];

/// A string literal's value with its byte offsets (quotes excluded).
type LitSpan = (String, usize, usize);

/// Each `@Name(…)` in `head`: the simple annotation name and its arguments'
/// byte range (offsets in `head`), minding nesting, strings and comments.
/// Annotations nested inside another annotation's arguments are only reported
/// when the outer one has no argument list scanned here.
fn annotations_of(head: &str) -> Vec<(String, usize, usize)> {
    let bytes = head.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(bytes, i),
            b'@' => {
                let mut j = i + 1;
                while j < bytes.len() && (ident(bytes[j] as char) || bytes[j] == b'.') {
                    j += 1;
                }
                while !head.is_char_boundary(j) {
                    j -= 1;
                }
                let simple = head[i + 1..j].rsplit('.').next().unwrap_or("").to_owned();
                let mut k = j;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if bytes.get(k) == Some(&b'(') {
                    // The annotation's arguments, minding nesting and strings.
                    let (mut close, mut depth) = (k + 1, 1usize);
                    while close < bytes.len() {
                        match bytes[close] {
                            b'"' | b'\'' => close = skip_string(bytes, close),
                            b'/' if matches!(bytes.get(close + 1), Some(b'/' | b'*')) => {
                                close = skip_comment(bytes, close)
                            }
                            b'(' | b'{' | b'[' => {
                                depth += 1;
                                close += 1;
                            }
                            b')' | b'}' | b']' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                                close += 1;
                            }
                            _ => close += 1,
                        }
                    }
                    if depth == 0 {
                        out.push((simple, k + 1, close));
                    }
                    i = close + 1;
                } else {
                    i = j;
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// The string literals in annotation `args`: `(value, value start, value end)`
/// with offsets in `args` (quotes excluded). Unterminated strings are skipped.
fn string_literals(args: &str) -> Vec<(String, usize, usize)> {
    let bytes = args.as_bytes();
    let mut out = Vec::new();
    let mut s = 0;
    while s < bytes.len() {
        if bytes[s] == b'"' {
            let e = skip_string(bytes, s);
            // Without the quotes; skip_string stops just past `"`.
            if e > s + 1 && bytes[e - 1] == b'"' {
                out.push((args[s + 1..e - 1].to_owned(), s + 1, e - 1));
                s = e;
            } else {
                s += 1; // unterminated: not a string
            }
        } else {
            s += 1;
        }
    }
    out
}

/// The value of `key = "…"`: the first string-valued `key` at nesting depth 0
/// in annotation `args`, with offsets in `args`. Strings are skipped while
/// looking, so `property="id"` never matches `key = "id"`.
fn annotation_string_arg(args: &str, key: &str) -> Option<(String, usize, usize)> {
    let bytes = args.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(bytes, i),
            b'(' | b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b')' | b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            _ if depth == 0 && args.is_char_boundary(i) && args[i..].chars().next().is_some_and(ident) => {
                let j = args[i..].char_indices().find(|&(_, c)| !ident(c)).map_or(args.len(), |(n, _)| i + n);
                if &args[i..j] == key {
                    let mut k = j;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if bytes.get(k) == Some(&b'=') {
                        k += 1;
                        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if bytes.get(k) == Some(&b'"') {
                            let e = skip_string(bytes, k);
                            if e > k + 1 && bytes[e - 1] == b'"' {
                                return Some((args[k + 1..e - 1].to_owned(), k + 1, e - 1));
                            }
                        }
                        i = k;
                        continue;
                    }
                }
                i = j;
            }
            _ => i += 1,
        }
    }
    None
}

/// The `#{…}` / `${…}` matches in one method's `@Select`/`@Insert`/`@Update`/
/// `@Delete` SQL string literals: `(string start, string end, params)` with
/// offsets in `head` (the declaration's annotations and signature). Array
/// values (`@Select({…})`) and nested annotations in other arguments are
/// skipped over, never read as SQL.
fn annotation_sql_of(head: &str) -> Vec<(usize, usize, Vec<LitSpan>)> {
    let mut out = Vec::new();
    for (simple, a, b) in annotations_of(head) {
        if !SQL_ANNOTATIONS.contains(&simple.as_str()) {
            continue;
        }
        let args = &head[a..b];
        for (value, cs, ce) in string_literals(args) {
            let params = sql_params(&value).into_iter().map(|(n, ps, pe)| (n, a + cs + ps, a + cs + pe)).collect();
            out.push((a + cs, a + ce, params));
        }
    }
    out
}

/// `@ResultMap("…")` references and `@Results(id = "…")` definitions in one
/// method's head: `(id, id start, id end)` with offsets in `head` (quotes
/// excluded). Every `@ResultMap` string counts, so `@ResultMap({"a", "b"})`
/// yields both.
fn result_map_of(head: &str) -> (Vec<LitSpan>, Vec<LitSpan>) {
    let mut refs = Vec::new();
    let mut defs = Vec::new();
    for (simple, a, b) in annotations_of(head) {
        let args = &head[a..b];
        if simple == "ResultMap" {
            refs.extend(string_literals(args).into_iter().map(|(v, s, e)| (v, a + s, a + e)));
        } else if simple == "Results"
            && let Some((v, s, e)) = annotation_string_arg(args, "id")
        {
            defs.push((v, a + s, a + e));
        }
    }
    (refs, defs)
}

/// The interface's name and methods (with their parameter names).
pub fn parse_java(text: &str) -> MapperInterface {
    let package =
        text.lines().find_map(|l| l.trim().strip_prefix("package ").map(|p| p.trim_end_matches(';').trim().to_owned()));
    let Some(i) = text.find("interface ") else { return MapperInterface::default() };
    let rest = &text[i + 10..];
    let indent = rest.len() - rest.trim_start().len();
    let simple: String = rest[indent..].chars().take_while(|c| ident(*c)).collect();
    let name = Some(match package {
        Some(p) => format!("{p}.{simple}"),
        None => simple.clone(),
    });
    let mut positions = Positions::new(text);
    let decl =
        Some(Named { name: simple.clone(), range: positions.range(i + 10 + indent, i + 10 + indent + simple.len()) });
    let body_start = text[i..].find('{').map_or(text.len(), |b| i + b + 1);
    let mut methods = Vec::new();
    let mut annotation_sql = Vec::new();
    let mut result_refs = Vec::new();
    let mut result_ids = Vec::new();
    let mut depth = 0;
    let mut paren = 0usize;
    let mut stmt_start = body_start;
    // Strings and comments may hold `{`, `}`, `(`, `)` or `;` (notably the
    // `#{…}` braces in annotation SQL), so skip them: braces inside
    // parentheses (annotation arguments) are not structural, and only
    // structural braces and semicolons split statements.
    let body = &text[body_start..];
    let body_bytes = body.as_bytes();
    let mut i = 0;
    while i < body.len() {
        let k = body_start + i;
        match body_bytes[i] {
            b'"' | b'\'' => i = skip_string(body_bytes, i),
            b'/' if matches!(body_bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(body_bytes, i),
            b'(' => {
                paren += 1;
                i += 1;
            }
            b')' => {
                paren = paren.saturating_sub(1);
                i += 1;
            }
            b'{' if paren == 0 => {
                depth += 1;
                i += 1;
            }
            b'}' if depth == 0 && paren == 0 => break,
            b'}' if paren == 0 => {
                depth -= 1;
                stmt_start = k + 1;
                i += 1;
            }
            // At interface level `;` always ends the statement: field and
            // method declarations cannot hold one inside parentheses, so an
            // unbalanced `(` from a broken line (e.g. `@ResultMap("` while
            // typing) resyncs here instead of swallowing the rest of the file.
            b';' if depth == 0 => {
                let stmt = &text[stmt_start..k];
                if let Some(decl) = scan_declaration(stmt)
                    && !stmt[..decl.parens.0].contains(" default ")
                {
                    let (s, e) = (stmt_start + decl.name.0, stmt_start + decl.name.1);
                    let list_base = stmt_start + decl.parens.0 + 1;
                    let method_name =
                        Named { name: stmt[decl.name.0..decl.name.1].to_owned(), range: positions.range(s, e) };
                    let params = params_of(&stmt[decl.parens.0 + 1..decl.parens.1])
                        .into_iter()
                        .map(|(name, ps, pe)| Param { name, range: positions.range(list_base + ps, list_base + pe) })
                        .collect();
                    let method = methods.len();
                    methods.push((method_name, params));
                    let mut strings = Vec::new();
                    let mut sql_params = Vec::new();
                    for (ss, se, ps) in annotation_sql_of(&stmt[..decl.parens.0]) {
                        strings.push(positions.range(stmt_start + ss, stmt_start + se));
                        sql_params.extend(ps.into_iter().map(|(n, ms, me)| Named {
                            name: n,
                            range: positions.range(stmt_start + ms, stmt_start + me),
                        }));
                    }
                    if !strings.is_empty() {
                        annotation_sql.push(AnnotationSql { method, strings, params: sql_params });
                    }
                    let (refs, defs) = result_map_of(&stmt[..decl.parens.0]);
                    result_refs.extend(refs.into_iter().map(|(v, rs, re)| ResultMapRef {
                        method,
                        name: Named { name: v, range: positions.range(stmt_start + rs, stmt_start + re) },
                    }));
                    result_ids.extend(defs.into_iter().map(|(v, ds, de)| {
                        (method, Named { name: v, range: positions.range(stmt_start + ds, stmt_start + de) })
                    }));
                }
                stmt_start = k + 1;
                paren = 0;
                i += 1;
            }
            _ => i += 1,
        }
    }
    MapperInterface { name, decl, methods, annotation_sql, result_refs, result_ids }
}

/// The declaration range of the type `simple` in a Java source file: the name
/// of a `class`/`interface`/`enum`/`record` (or `@interface`) declaration
/// whose name is exactly `simple`, at type level (not a method-local one).
/// `None` when the file does not declare it (a same-named class elsewhere).
fn type_declaration(text: &str, simple: &str) -> Option<Range> {
    type_declarations(text).into_iter().find(|d| d.name == simple).map(|d| d.range)
}

/// Every type a Java (or Kotlin) source file declares at its top level (nested
/// ones too — a scan cannot cheaply tell), each as its simple name and the
/// name's range. Generics (`class Foo<T>`) and modifiers/annotations before
/// the keyword are fine; strings and comments are skipped, so a class name
/// quoted in a string never counts. The indexer prefixes these with the
/// package line into `type:{fqn}#` keys, and publishes the simple name as its
/// own key. `object` (a Kotlin declaration) is included; in Java it
/// is only ever an identifier followed by a name inside a declaration, which
/// this shape cannot produce.
fn type_declarations(text: &str) -> Vec<Named> {
    const KINDS: [&str; 6] = ["class", "interface", "enum", "record", "@interface", "object"];
    let bytes = text.as_bytes();
    let mut positions = Positions::new(text);
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(bytes, i),
            _ => {
                // A candidate keyword must start a word and end before a
                // non-word char (so `classes` never matches `class`).
                for kind in KINDS {
                    if text[i..].starts_with(kind)
                        // A non-ASCII byte before the keyword belongs to an
                        // identifier char (Java identifiers are Unicode): no
                        // keyword starts there.
                        && (i == 0 || bytes[i - 1] >= 0x80 || !ident(bytes[i - 1] as char))
                        && !text[i + kind.len()..].starts_with(|c: char| ident(c))
                    {
                        // The next name-like word is the type's name.
                        let mut j = i + kind.len();
                        while j < bytes.len() && (bytes[j].is_ascii_whitespace() || bytes[j] == b'&') {
                            j += 1;
                        }
                        let name: String = text[j..].chars().take_while(|c| ident(*c)).collect();
                        if !name.is_empty() {
                            let end = j + name.len();
                            out.push(Named { name, range: positions.range(j, end) });
                        }
                    }
                }
                // Step to the next character, never into one: a single-byte
                // step lands inside a multi-byte code point, where `text[i..]`
                // would panic (a legal non-ASCII identifier in the file).
                i += 1;
                while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
                    i += 1;
                }
            }
        }
    }
    out
}

/// The members of the class `of` in a Java source file: each field's name and
/// each getter's property name (`getName` → `name`), with the range of the
/// member's own name. Strings and comments are skipped. The shape is matched
/// cheaply, not parsed: inside the class body a field is `… name =` or `…
/// name;`, a getter `… name(…) {…}` — its property is the identifier of the
/// first `return <name>;` in the body (a computed getter's real field), else
/// the getter's own name decapitalized. Nested braces (initializers, inner
/// classes) deepen and their contents are skipped, so an inner class's
/// `name =` assignments do not count as fields.
pub fn class_members(text: &str, of: &str) -> Vec<Named> {
    let Some(decl) = type_declarations(text).into_iter().find(|d| d.name == of) else {
        return Vec::new();
    };
    let bytes = text.as_bytes();
    // The class body starts at the first `{` past the name (generics and
    // `extends`/`implements` clauses come before it; a `class` matched inside
    // a string was already skipped by `type_declarations`). `Named` ranges
    // hold positions, so the byte offset comes back through `offset`.
    let name_end = offset(text, decl.range.end).unwrap_or(0);
    let Some(open) = bytes[name_end..].iter().position(|b| *b == b'{').map(|p| name_end + p) else {
        return Vec::new();
    };
    let mut positions = Positions::new(text);
    let mut out: Vec<Named> = Vec::new();
    let mut seen = BTreeSet::new();
    // Walk the class body. Depth 1 is the class itself; deeper braces
    // (initializers, nested classes, method bodies) are skipped — their
    // `name =` and `name(` shapes are not members.
    let mut i = open + 1;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(bytes, i),
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                i += 1;
            }
            b';' => i += 1,
            _ if ident(bytes[i] as char) => {
                // A candidate name: an ident run at member level.
                let j = text[i..].find(|c: char| !ident(c)).map_or(text.len(), |n| i + n);
                let name = &text[i..j];
                let mut k = j;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                match bytes.get(k) {
                    // `name =` (a field with an initializer) or `name;`
                    // (without) at member level: a field declaration's own
                    // name. `foo.bar =` (deeper ident) does not reach here —
                    // only the run after `;`/`{`/`}` does.
                    Some(b'=' | b';') if depth == 1 && !name.is_empty() => {
                        if seen.insert(name.to_owned()) {
                            out.push(Named { name: name.to_owned(), range: positions.range(i, j) });
                        }
                        i = j;
                    }
                    // `name(` at member level: a method. A getter `getX`/`isX`
                    // names the property `x`; the identifier of the body's
                    // first `return x;` is preferred (a computed getter
                    // returns its real field).
                    Some(b'(')
                        if depth == 1 && (name.starts_with("get") || name.starts_with("is")) && name.len() > 3 =>
                    {
                        // The parameter list's matching `)`, then the body.
                        let mut p = 1usize;
                        let mut m = k + 1;
                        while m < bytes.len() && p > 0 {
                            match bytes[m] {
                                b'(' => p += 1,
                                b')' => p -= 1,
                                b'"' | b'\'' => m = skip_string(bytes, m),
                                b'/' if matches!(bytes.get(m + 1), Some(b'/' | b'*')) => m = skip_comment(bytes, m),
                                _ => {}
                            }
                            if p > 0 {
                                m += 1;
                            }
                        }
                        let head = if name.starts_with("get") { 3 } else { 2 };
                        let (s, e) = if bytes.get(m + 1) == Some(&b'{') {
                            let close = find_matching_brace(bytes, m + 1);
                            returned_name(&text[m + 1..close]).map_or((i + head, j), |(s, e)| (m + 1 + s, m + 1 + e))
                        } else {
                            (i + head, j)
                        };
                        let prop = text[s..e].chars().map(|c| c.to_ascii_lowercase()).collect::<String>();
                        if seen.insert(prop.clone()) {
                            out.push(Named { name: prop, range: positions.range(s, e) });
                        }
                        i = j;
                    }
                    _ => i = j,
                }
            }
            _ => {
                // Step to the next character, never into one: `ident(bytes[i]
                // as char)` on a continuation byte (0x80..0xC0) is false and a
                // single-byte step would land inside the code point, where
                // `text[i..]` panics. A non-ASCII identifier run (`int 计数;`)
                // skips whole chars, its `name =` shapes untouched (a
                // continuation byte never reads as `=`/`(`/`;`).
                i += 1;
                while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
                    i += 1;
                }
            }
        }
    }
    out
}

/// The first identifier of an OGNL expression — the parameter property the
/// expression reads first: `name != null` → `name` at 0, `user.age > 18` →
/// `user`, `ids.size() > 0` → `ids`. String literals (`'%' + user.name`) and
/// the entities an attribute value holds unexpanded (`&quot;user&quot;`,
/// `&gt;`) are stepped over, so a name inside either is never the root; a
/// static reference `@com.acme.Util@ok()` names a class, not a property —
/// nothing. Returned with the identifier's offset in characters, the
/// editor's columns, ready to anchor a link on the identifier itself.
pub fn ognl_root(expr: &str) -> Option<(usize, String)> {
    let mut rest = expr;
    let mut col = 0usize;
    let mut at_static = false;
    loop {
        let Some(c) = rest.chars().next() else { return None };
        let next = match c {
            // A string literal up to its closing quote; unterminated: nothing.
            '\'' | '"' => &rest[rest[1..].find(c)? + 2..],
            // An entity-encoded quote (`&quot;…&quot;`, the shape an XML
            // attribute holds) pairs like a raw one; any other entity
            // (`&gt;`, `&amp;`) is noise up to its `;`.
            '&' => {
                let mark = ["&quot;", "&apos;"].into_iter().find(|q| rest.starts_with(*q));
                match mark {
                    Some(mark) => {
                        let body = &rest[mark.len()..];
                        &body[body.find(mark)? + mark.len()..]
                    }
                    None => &rest[rest.find(';')? + 1..],
                }
            }
            _ if ident(c) => {
                let end = rest.find(|c: char| !ident(c)).unwrap_or(rest.len());
                // A run starting with a digit is a number, not a property.
                if c.is_ascii_digit() {
                    col += rest[..end].chars().count();
                    at_static = false;
                    rest = &rest[end..];
                    continue;
                }
                // An identifier right after `@` is a static reference.
                if at_static {
                    return None;
                }
                return Some((col, rest[..end].to_owned()));
            }
            _ => &rest[c.len_utf8()..],
        };
        let taken = &rest[..rest.len() - next.len()];
        col += taken.chars().count();
        at_static = taken.ends_with('@');
        rest = next;
    }
}

/// The offset just past the `}` matching the `{` at `open`.
fn find_matching_brace(bytes: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(bytes, i),
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        // Single-byte steps only land inside a code point when a multi-byte
        // char holds `{`/`}` bytes — impossible: UTF-8 continuation bytes are
        // always 0x80..0xC0, never ASCII.
        i += 1;
    }
    bytes.len()
}


/// The identifier of the first `return <ident>;` in `body`, with the id's
/// start and end offsets in `body`. `None` when there is none (an abstract
/// getter, one returning an expression, an empty body).
fn returned_name(body: &str) -> Option<(usize, usize)> {
    let bytes = body.as_bytes();
    let mut i = 0;
    while let Some(at) = body[i..].find("return ") {
        let start = i + at + 7;
        let name: String = body[start..].chars().take_while(|c| ident(*c)).collect();
        if name.is_empty() {
            // Step a whole character: `start` may sit on a multi-byte code
            // point (a non-ASCII identifier), where a single-byte step would
            // put `body[i..]` inside it and panic.
            i = start + body[start..].chars().next().map_or(0, char::len_utf8);
            continue;
        }
        let end = start + name.len();
        let mut k = end;
        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
            k += 1;
        }
        if bytes.get(k) == Some(&b';') {
            return Some((start, end));
        }
        i = end;
    }
    None
}

/// Statement-call methods: `session.selectList("ns.id", …)` and friends.
/// The default of the `callMethods` setting (Statement Calls settings page),
/// which the user can extend.
const CALL_METHODS: [&str; 7] = ["selectList", "selectMap", "selectOne", "select", "insert", "update", "delete"];

/// Receiver classes a statement call may appear on: the default of the
/// `callClasses` setting. An empty `callClasses` setting (not unset) means any
/// receiver counts — matching by method name alone, as before the setting
/// existed.
const CALL_CLASSES: [&str; 3] =
    ["org.mybatis.spring.SqlSessionTemplate", "org.apache.ibatis.session.SqlSession", "org.apache.ibatis.session.SqlSessionFactory"];

/// The strings of a JSON array of strings, the shape [`host::setting`] returns
/// for a string-list setting: `["a", "b"]`. Anything else, or an empty string,
/// yields nothing. Escapes are not decoded — the setting holds method names.
fn parse_string_array(json: &str) -> Option<Vec<String>> {
    let bytes = json.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'[') {
        return None;
    }
    i += 1;
    let mut out = Vec::new();
    loop {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        match bytes.get(i) {
            Some(b']') => return Some(out),
            Some(b'"') => {
                let end = skip_string(bytes, i);
                if bytes.get(end - 1) != Some(&b'"') {
                    return None;
                }
                out.push(json[i + 1..end - 1].to_owned());
                i = end;
            }
            _ => return None,
        }
    }
}

/// A statement call in an ordinary class: the statement string (its value's
/// range) and the offset just past the call's opening `(`, where the id's
/// range starts. Offsets are in the scanned text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallRef {
    pub statement: (String, usize, usize),
}

/// `SqlSession` calls by statement name in ordinary (non-interface) classes:
/// each `<receiver>.<method>("ns.id"` string literal, where `<method>` is one
/// of `methods` (the user's configured call methods) and the receiver — the
/// `ident` chain before the dot, whose segments may close with `()`
/// (`getSqlSession().selectList`) — names one of `classes` (see
/// [`receiver_matches`]). An empty `classes` means any receiver counts: the
/// string's shape decides (`ns.id`, both Java identifiers), so no type
/// analysis is needed and the same navigation works for `Mapper` fields, `DAO`
/// helpers or `BaseMapper` delegates. Comments are skipped, so
/// `// session.delete("a.b")` does not count; a namespace alone (`"ns."`) is
/// ignored, as ids never end in a dot.
pub fn parse_calls(text: &str, methods: &[String], classes: &[String]) -> Vec<CallRef> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(bytes, i),
            // ASCII only: a byte inside a multibyte code point is no char
            // boundary, so `text[i..]` would panic, and no call method starts
            // with a non-ASCII byte anyway.
            _ if bytes[i].is_ascii() && ident(bytes[i] as char) => {
                let j = text[i..].char_indices().find(|&(_, c)| !ident(c)).map_or(text.len(), |(n, _)| i + n);
                let word = &text[i..j];
                if methods.iter().any(|m| m == word) {
                    let mut k = j;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if bytes.get(k) == Some(&b'(') {
                        let receiver = receiver_chain(text, i);
                        let receiver_ok = classes.is_empty()
                            || receiver.as_deref().is_some_and(|r| receiver_matches(r, classes));
                        if receiver_ok {
                            k += 1;
                            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                                k += 1;
                            }
                            if bytes.get(k) == Some(&b'"') {
                                let e = skip_string(bytes, k);
                                if e > k + 1 && bytes[e - 1] == b'"' {
                                    let value = &text[k + 1..e - 1];
                                    if value.contains('.') && !value.ends_with('.') {
                                        out.push(CallRef { statement: (value.to_owned(), k + 1, e - 1) });
                                    }
                                }
                                i = e;
                                continue;
                            }
                        }
                    }
                }
                i = j;
            }
            _ => {
                // Step a whole character, never into one (the ident arm's
                // `text[i..]` slice needs `i` on a char boundary).
                i += 1;
                while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
                    i += 1;
                }
            }
        }
    }
    out
}

/// One typed call site: `receiver.method(` — the method name's text and range
/// (`name` covers just the identifier, so the link sits on it, Ctrl+click
/// friendly), and the receiver chain's text for the declaration lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallSite {
    pub receiver: String,
    pub name: String,
    pub range: Range,
}

/// A declaration of the same file: `Type name` (a field, a parameter or a
/// local) or a Kotlin `name: Type`, with the type's text, the declaration's
/// position (the name's start — the scope a call resolves in) and the scope's
/// shape: `block: Some((open_line, close_line))` for a parameter or local
/// (visible to its enclosing block's end), `None` for a field (visible to the
/// file's end — fields are read before any method body, so order does not
/// matter).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Declared {
    name: String,
    type_name: String,
    at: Position,
    block: Option<(u32, u32)>,
}

impl Declared {
    fn new(name: &str, type_name: &str, at: Position) -> Self {
        Declared { name: name.to_owned(), type_name: type_name.to_owned(), at, block: None }
    }

    fn in_block(mut self, open: Position, close: Position) -> Self {
        self.block = Some((open.line, close.line));
        self
    }
}

/// The typed call sites of a Java (or Kotlin) service: each `<receiver>.<method>(
/// ` whose method is not one of the string-call methods (those are `parse_calls`'s
/// business — a `session.selectList("ns.id")` is never a mapper method), nor a
/// control-flow keyword (`if`, `for`, `return`, …) or literal (`new`, `super`).
/// Comments and strings are skipped, as in `parse_calls`. The receiver is kept
/// whole (`this.userMapper` — the declaration lookup matches its last segment);
/// a bare call (`foo(`) has no receiver and does not count, nor does a call on
/// a result chain (`mapper.findById(id).getName()`, whose receiver is the
/// return value — only the innermost `x.y(` sites are listed, `y`'s receiver
/// being the plain name `mapper`). The string-call methods (`selectList` and
/// friends) are *not* excluded: `userMapper.insert(u)` is a typed call on a
/// declared mapper, and the two features gate differently (a string literal
/// argument vs a declared type), so they cannot claim the same site.
pub fn parse_call_sites(text: &str) -> Vec<CallSite> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(bytes, i),
            // ASCII only, as in `parse_calls`: a byte inside a multibyte code
            // point is no char boundary, and no method name starts non-ASCII.
            _ if bytes[i].is_ascii() && ident(bytes[i] as char) => {
                let j = text[i..].char_indices().find(|&(_, c)| !ident(c)).map_or(text.len(), |(n, _)| i + n);
                let word = &text[i..j];
                let mut k = j;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                // `word(` — a method name only when a `.` directly precedes
                // it: a declaration (`public User find(`) has its return type
                // there, a call (`userMapper.find(`) the dot. The receiver is
                // the `x.y` chain before that dot (`receiver_chain`'s shape,
                // ending at the dot) — control-flow heads (`return`, `this`)
                // match no declaration, so they drop out here.
                if bytes.get(k) == Some(&b'(') && !CONTROL_WORDS.contains(&word) {
                    let mut p = i;
                    while p > 0 && bytes[p - 1].is_ascii_whitespace() {
                        p -= 1;
                    }
                    if p > 0 && bytes[p - 1] == b'.' {
                        // The chain may read as `return.mapper` (`return
                        // mapper.find(x)`) — harmless: the head names no
                        // declared value and the lookup matches the chain's
                        // *tail*, the real receiver. `this.` keeps its field
                        // (`this.userMapper` → `userMapper`).
                        if let Some(receiver) = receiver_chain(text, i) {
                            let range = Range::new(position(text, i), position(text, j));
                            out.push(CallSite { receiver, name: word.to_owned(), range });
                        }
                    }
                }
                i = j;
            }
            _ => {
                // Step a whole character, never into one (the ident arm's
                // `text[i..]` slices need `i` on a char boundary; the default
                // arm's single-byte step would land inside a multi-byte char).
                i += 1;
                while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
                    i += 1;
                }
            }
        }
    }
    out
}

/// Words that start a statement, not a call: an `if(` / `for(` / `return(x)`
/// shape is control flow, `new`/`super` are language literals; none may name a
/// mapper method (a mapper method is never lowercase-keyword shaped — and even
/// if a user wrote one, a missed arrow is the safe loss). `this` is here too —
/// `this.foo(` is a legal call *method-name* shape to skip as a bare word —
/// but a receiver chain's head of `this` is kept (see `parse_call_sites`).
const CONTROL_WORDS: [&str; 12] = ["if", "for", "while", "switch", "catch", "return", "new", "super", "this", "throw", "assert", "do"];

/// Words that read as a declaration's *type* in `java_declarations`'s pairing
/// but declare a type themselves, not a value: `class S {` pairs `(S, class)`.
/// The declared-name lookup would never match a value named `S` typed `class`
/// — but the false pair would shadow nothing; skipping it keeps the output
/// honest. `record`/`enum`/`interface` before a name pair the same way.
const TYPE_KEYWORDS: [&str; 4] = ["class", "interface", "enum", "record"];

/// The declarations of a Java file that name a mapper-typed value: `Type name`
/// in every shape the single pass meets — a field (`private UserMapper
/// userMapper;`, with modifiers/annotations before the type), a parameter
/// (`(UserMapper userMapper)`), a local (`UserMapper mapper = …`) or a
/// for-each (`for (UserMapper m : list)`). The pass walks identifier runs and
/// pairs each run with the one before it: when `prev run` are separated by
/// whitespace only and the run after `name` ends the declaration (`;` `)` `,`
/// `=` `{` or a `:` of a for-each), the pair is a `Type name` declaration —
/// `private` then reads as the type and `UserMapper` as the name, but the
/// *next* pairing (`UserMapper userMapper;`) is the real one and wins; the
/// false pair (`private UserMapper` followed by the identifier
/// `userMapper`, no terminator) fails its check and is dropped. A
/// `receiver.method` shape never pairs: the `.` between the runs is not
/// whitespace.
fn java_declarations(text: &str) -> Vec<Declared> {
    let bytes = text.as_bytes();
    let mut out: Vec<Declared> = Vec::new();
    let mut i = 0;
    // The previous identifier run's text, when the gap to the current one is
    // whitespace only (a `.` or any other joiner resets it to `None`).
    let mut prev: Option<String> = None;
    // Brace depth (strings/comments hold no structural braces — they are
    // skipped) and, per open brace, the line it opened on: a declaration
    // inside depth ≥ 2 (a class body is depth 1) is a parameter or a local,
    // and its scope ends at the close of its enclosing block. The `(` of a
    // parameter list also opens a scope — a `depth` of parens rides along so
    // `(UserMapper mapper, Other other)` reads at the method's brace depth and
    // each parameter's block is the parameter list's `)`… no: parameters live
    // to the method's *body* end, so the block recorded is the next `{` at or
    // after the parameter list's `)` (see the `(` arm below).
    let mut depth = 0usize;
    let mut opens: Vec<Position> = Vec::new();
    // For declarations just seen in a `(`-list (parameters): the indexes of
    // the entries whose scope's open brace is awaited — the method body's `{`
    // past the list's `)`. Every `,`/`)`-terminated pairing joins the wait, so
    // a whole parameter list is scoped, not only its last member.
    let mut await_bodies: Vec<usize> = Vec::new();
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                i = skip_string(bytes, i);
                prev = None;
            }
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => {
                i = skip_comment(bytes, i);
                prev = None;
            }
            _ if bytes[i].is_ascii() && ident(bytes[i] as char) => {
                let j = text[i..].char_indices().find(|&(_, c)| !ident(c)).map_or(text.len(), |(n, _)| i + n);
                let word = &text[i..j];
                if let Some(type_name) = &prev {
                    // The declared value follows the name: `;` `)` `,` `=`
                    // `{` (a field, a parameter, a local, a record component)
                    // or `:` (a for-each). Anything else (`userMapper.find`,
                    // `new UserMapper(`) is no declaration.
                    let mut m = j;
                    while m < bytes.len() && bytes[m].is_ascii_whitespace() {
                        m += 1;
                    }
                    if matches!(bytes.get(m), Some(b';' | b')' | b',' | b'=' | b'{' | b':'))
                        // `class S` / `interface I` pair their name with the
                        // keyword — no type is named `class`.
                        && !TYPE_KEYWORDS.contains(&type_name.as_str())
                    {
                        let mut d = Declared::new(word, type_name, position(text, i));
                        // A parameter ends its pairing with `)`/`,`; its scope
                        // is the method body's block, opened at the next `{`
                        // (the `(` arm below notes which declaration awaits).
                        // A local (`=`, `;`, for-each `:` inside a body) is
                        // bound to the block open around it right here — a
                        // local never survives its method/an inner block, so
                        // it must not stay file-wide and shadow the field in
                        // a later method.
                        if matches!(bytes.get(m), Some(b')' | b',')) {
                            await_bodies.push(out.len());
                        } else if depth >= 2
                            && let Some(&open) = opens.last()
                        {
                            d = d.in_block(open, Position::new(u32::MAX, 0));
                        }
                        out.push(d);
                    }
                }
                prev = Some(word.to_owned());
                i = j;
            }
            b'.' => {
                prev = None;
                i += 1;
            }
            b'{' => {
                let open = position(text, i);
                // The parameter list's body brace: every declaration awaiting
                // one takes this block as its scope (several parameters share
                // it — the list's `,`s each join the same wait).
                for idx in await_bodies.drain(..) {
                    // The block's close is unknown yet; the matching `}` arm
                    // back-fills every open block's end by its open line.
                    out[idx] = out[idx].clone().in_block(open, Position::new(u32::MAX, 0));
                }
                depth += 1;
                opens.push(open);
                prev = None;
                i += 1;
            }
            b'}' => {
                // Back-fill: every declaration scoped to this block learns its
                // close line. A block opened at depth d closes with this `}`;
                // declarations record the open line, so match on it.
                if let Some(&open) = opens.last() {
                    let close = position(text, i);
                    for d in out.iter_mut() {
                        if let Some((o, e)) = d.block
                            && o == open.line
                            && e == u32::MAX
                        {
                            d.block = Some((o, close.line));
                        }
                    }
                }
                depth = depth.saturating_sub(1);
                opens.pop();
                prev = None;
                i += 1;
            }
            b'(' | b'[' => {
                // An argument list's `(` ends the `Type name` pair as surely as
                // any joiner: `findById(1)` must not pair `1` with `findById`.
                prev = None;
                i += 1;
            }
            _ => {
                // Step a whole character, never into one: from a multi-byte
                // code point a single byte step would split it. Whitespace
                // keeps `prev` (the `Type name` pair spans it); any other
                // byte — including the continuation bytes now skipped — is a
                // joiner that breaks the pair.
                i += 1;
                let joined = bytes[i - 1].is_ascii_whitespace();
                while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
                    i += 1;
                }
                if !joined {
                    prev = None;
                }
            }
        }
    }
    out
}

/// The declarations of a Kotlin file: `name: Type` (a property, a parameter or
/// a local — the colon decides), with the type's last dotted segment as its
/// text (`userMapper: UserMapper`), and the type may close with `?` (nullable)
/// or generics (`Mapper<User>` — the `>` stops the scan, which only needs the
/// segment before any `<`). Braces are tracked like the Java scan's: a
/// constructor parameter (inside the class's primary-construction `(...)`)
/// and a property belong to the enclosing block; a `val`/`var` parameter of a
/// function lives to that function's block's end.
fn kotlin_declarations(text: &str) -> Vec<Declared> {
    let bytes = text.as_bytes();
    let mut out: Vec<Declared> = Vec::new();
    let mut i = 0;
    // Open blocks, by the line each opened on; a declaration inside any block
    // is scoped to it. Kotlin's constructor parameters
    // (`class S(private val userMapper: UserMapper)`) sit inside the class's
    // braces in the common shape, so the enclosing block is the class body —
    // the parameter's visibility then matches the property it doubles as.
    let mut opens: Vec<Position> = Vec::new();
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(bytes, i),
            b'{' => {
                opens.push(position(text, i));
                i += 1;
            }
            b'}' => {
                if let Some(&open) = opens.last() {
                    let close = position(text, i);
                    for d in out.iter_mut() {
                        if let Some((o, e)) = d.block
                            && o == open.line
                            && e == u32::MAX
                        {
                            d.block = Some((o, close.line));
                        }
                    }
                }
                opens.pop();
                i += 1;
            }
            _ if bytes[i].is_ascii() && ident(bytes[i] as char) => {
                let j = text[i..].char_indices().find(|&(_, c)| !ident(c)).map_or(text.len(), |(n, _)| i + n);
                let mut k = j;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                // `name: Type` — the colon right after whitespace. Everything
                // up to the shape's end (`,`, `)`, `=`, `{`, newline…) is the
                // type; its last identifier run is the type's name, so a
                // dotted FQN and nullable/generic tails all reduce right.
                if bytes.get(k) == Some(&b':') {
                    let name = &text[i..j];
                    let mut m = k + 1;
                    let mut type_end = m;
                    while m < bytes.len() {
                        // Whole chars only: a non-ASCII type name (`用户映射`)
                        // must be stepped by its width, never by one byte.
                        let Some(c) = text[m..].chars().next() else { break };
                        if m + c.len_utf8() > bytes.len() || bytes[m] == b'\n' {
                            break;
                        }
                        let step = c.len_utf8();
                        let fits = c == '.' || c == '<' || c == '>' || c == '?' || c.is_whitespace() || ident(c);
                        if !fits {
                            break;
                        }
                        if !c.is_whitespace() {
                            type_end = m + step;
                        }
                        m += step;
                    }
                    if let Some((type_name, _, _)) = last_ident(&text[k + 1..type_end]) {
                        let mut d = Declared::new(name, &type_name, position(text, i));
                        // Inside any block the scope is that block; at the
                        // file's top level (no block open) it is the file.
                        if let Some(&open) = opens.last() {
                            d = d.in_block(open, Position::new(u32::MAX, 0));
                        }
                        out.push(d);
                    }
                    i = type_end.max(j);
                } else {
                    i = j;
                }
            }
            _ => {
                // Step a whole character: the type scan above accepts bytes
                // 0x80..0xC0 (`ident(bytes[m] as char)` is false for them, but
                // `type_end` may still land on one through a whitespace step),
                // and a single-byte step from a non-ASCII char would split it.
                i += 1;
                while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
                    i += 1;
                }
            }
        }
    }
    out
}

/// The declaration visible at a call site: among the file's same-named ones,
/// the last declared **before** the call whose scope still holds — a field
/// (`block: None`) is visible to the file's end (fields are read before any
/// method body, so source order does not matter), a parameter or local
/// (`block: Some((open, close))`) only to its block's close line. A call
/// before the only declaration of its name cannot happen in legal code (a
/// field is declared at the top, a method's calls come after its parameters),
/// so the file's-first fallback only answers scans of broken or generated
/// fragments, where any match beats none. Two methods' same-named parameters
/// thus resolve independently — the first method's call never claims the
/// second's type, and a parameter stops shadowing a field when its method
/// ends.
fn visible_declaration<'d>(decls: &'d [Declared], name: &str, at: Position) -> Option<&'d Declared> {
    let visible =
        |d: &&'d Declared| d.name == name && d.at <= at && d.block.is_none_or(|(_, close)| at.line <= close);
    decls.iter().rev().find(visible).or_else(|| decls.iter().find(|d| d.name == name))
}

/// The receiver chain of a call whose method name starts at `end`: the `ident`
/// segments before it, joined by dots, each optionally closing with an empty
/// call — `getSqlSession().template.selectList` names `getSqlSession.template`.
/// `None` when nothing names a receiver (a bare call, or the chain is cut by
/// anything but dots and `()`).
fn receiver_chain(text: &str, mut end: usize) -> Option<String> {
    let bytes = text.as_bytes();
    let mut parts: Vec<&str> = Vec::new();
    loop {
        // Separators between segments: whitespace (a chain may wrap across
        // lines — `this.getSqlSession()\n    .selectList(...)` still names
        // `this.getSqlSession`), the dot, and the empty call `()`.
        loop {
            if end > 0 && bytes[end - 1].is_ascii_whitespace() {
                end -= 1;
            } else if end > 0 && bytes[end - 1] == b'.' {
                end -= 1;
            } else if end >= 2 && bytes[end - 1] == b')' && bytes[end - 2] == b'(' {
                end -= 2;
            } else {
                break;
            }
        }
        let seg_end = end;
        while end > 0 && bytes[end - 1].is_ascii() && ident(bytes[end - 1] as char) {
            end -= 1;
        }
        if seg_end == end {
            break;
        }
        parts.push(&text[end..seg_end]);
    }
    (!parts.is_empty()).then(|| parts.into_iter().rev().collect::<Vec<_>>().join("."))
}

/// Whether a call's receiver names one of the configured classes, so the call
/// may be a statement call. Matched on the receiver's last segment against
/// each entry's, case-insensitively, three ways: equal (`template` ≡
/// `SqlSessionTemplate`), one ending with the other (`session` ≡ `SqlSession`,
/// `sqlSessionTemplate` ≡ `org.mybatis.spring.SqlSessionTemplate`), or the
/// receiver being the entry's getter (`getSqlSession` ≡ `SqlSession`) — so a
/// helper that returns a configured class counts too. Needs no type analysis.
/// A call with no receiver (`selectList("ns.id")`) names no class and does not
/// count, and a match needs four or more characters on the shorter side, so a
/// stray short entry matches nothing by suffix luck.
fn receiver_matches(receiver: &str, classes: &[String]) -> bool {
    let seg = receiver.rsplit('.').next().unwrap_or(receiver).to_lowercase();
    let hits = |name: &str, simple: &str| {
        if name.len().min(simple.len()) < 4 {
            return false;
        }
        name == simple || name.ends_with(simple) || simple.ends_with(name)
    };
    classes.iter().any(|class| {
        let simple = class.trim().rsplit('.').next().unwrap_or("").trim().to_lowercase();
        !simple.is_empty() && (hits(&seg, &simple) || seg.strip_prefix("get").is_some_and(|rest| hits(rest, &simple)))
    })
}

/// `namespace="com.acme.UserMapper"` in an XML file, either quote.
fn namespace_query(namespace: &str) -> TextQuery {    let mut escaped = String::with_capacity(namespace.len());
    for c in namespace.chars() {
        if r"\.+*?()|[]{}^$#&-~".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    TextQuery {
        pattern: format!(r#"namespace\s*=\s*["']{escaped}["']"#),
        regex: true,
        case_sensitive: true,
        include: vec!["**/*.xml".into()],
        ..Default::default()
    }
}

fn project_of(path: &str) -> Option<Project> {
    host::projects()
        .ok()?
        .into_iter()
        .filter(|p| p.root().is_ok_and(|r| is_under(path, &r)))
        .max_by_key(|p| p.root().map(|r| r.len()).unwrap_or(0))
}

/// Length of the longest shared path-component prefix of two roots: the
/// module roots of one workspace group share most of their path (`F:\git\vp`
/// of `F:\git\vp\quartz` and `F:\git\vp\quartz-web`), so it ranks the roots
/// nearest the caller first when sweeping the other projects for an XML.
fn common_prefix_len(a: &str, b: &str) -> usize {
    let sep = ['/', '\\'];
    a.split(sep).zip(b.split(sep)).take_while(|(x, y)| x == y).map(|(x, _)| x.len() + 1).sum()
}

/// Whether `path` is `root` or inside it (`/proj-x/a` is not inside `/proj`).
fn is_under(path: &str, root: &str) -> bool {
    path.strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || root.ends_with(['/', '\\']) || rest.starts_with(['/', '\\']))
}

/// A parsed mapper XML and the fingerprint of the text it was parsed from:
/// the file is re-parsed only when its text changed (an edited file), so a
/// file calling a mapper many times parses it once.
#[derive(Clone, Debug)]
struct CachedXml {
    /// The text's length and hash.
    fingerprint: (usize, u64),
    xml: MapperXml,
}

/// Fingerprint of a text: its length and an FNV-1a hash of its bytes. Two
/// texts with the same fingerprint are the same text with overwhelming
/// probability — enough to tell an edited file from an unchanged one.
fn fingerprint(text: &str) -> (usize, u64) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (text.len(), hash)
}

/// The persisted index: one project root's namespace → the XML mapping it.
/// Only hits are kept (misses are cheap to look up again and go stale more
/// easily); on load each entry is re-proven by reading the XML (which also
/// drops entries whose file moved or died while the IDE was off).
#[derive(Default, Serialize, Deserialize)]
struct SavedIndex {
    /// project root → namespace → the XML paths mapping it (a namespace may
    /// be split over several files).
    roots: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

#[derive(Default)]
pub struct Navigator {
    /// project root → namespace → (when it was looked up, the XMLs mapping it,
    /// if any). Started from [`Navigator::load_index`] (the storage copy, when
    /// the last exit was clean) and saved back by [`Navigator::save_index`].
    xml_index: BTreeMap<String, BTreeMap<String, (Instant, Option<Vec<String>>)>>,
    /// The Kotlin interface of a namespace, cached per root like `xml_index`
    /// (a Kotlin file may be named unlike the interface, which only a search
    /// finds; see [`Navigator::interface_for`]). Not persisted: it is rebuilt
    /// by the lookups of a session.
    kotlin_index: BTreeMap<String, BTreeMap<String, (Instant, Option<String>)>>,
    /// XML path → its parsed contents and the fingerprint of the text they
    /// came from. A file calling one mapper many times (a class with dozens of
    /// statement calls) parses that mapper once: the XML is read and parsed
    /// per *call* otherwise, which outlasts the editor call's deadline and
    /// makes the IDE drop every marker of the file. An entry is dropped when
    /// the file changes (see [`Navigator::invalidate`]).
    parsed: BTreeMap<String, CachedXml>,
    /// Other mappers looked up for the file being linked (see [`MAX_OTHER_MAPPERS`]).
    other_mappers: BTreeSet<String>,
    /// Java types looked up for the file being linked (see [`MAX_TYPES`]).
    types: BTreeSet<String>,
    /// Java classes whose members were read for the file being linked, with
    /// their file and member lists: one file read serves all the properties
    /// of one resultMap (`<id>` + a dozen `<result>`s), and the map is
    /// dropped when the next editor call starts.
    members: BTreeMap<String, (String, Vec<Named>)>,
    /// The user's call methods (the `callMethods` setting), `None` until the
    /// first read; `load_call_methods` fills it, `handle_events` clears it.
    call_methods: Option<Vec<String>>,
    /// The user's receiver classes (the `callClasses` setting), `None` until
    /// the first read; `load_call_methods` fills it, `handle_events` clears it.
    call_classes: Option<Vec<String>>,
    /// Fresh namespace lookups spent by the editor call running now; reset
    /// where each call starts (`links` / `call_links`).
    call_lookups: usize,
    /// Mapper-interface types resolved from scratch for the editor call's
    /// typed call sites (`call_site_links`); reset with `call_lookups`.
    call_site_lookups: usize,
    /// The project root of the most recently opened file: when a file of
    /// another root opens, the user has switched projects and the index is
    /// persisted (see [`Navigator::on_file_opened`]).
    last_root: Option<String>,
    /// The background sweep's progress task, begun by the first editor call
    /// that needs a fresh namespace lookup (`begin_task` lifts that call's
    /// budget to the background one, so files + a project search may outlast
    /// the editor call's deadline without crashing the plugin); dropped when
    /// the lookup resolved without needing the other projects, or when the
    /// sweep is done. `None` when no task is running. Tasks end with the call
    /// that began them, so this is really per editor call; `None` just marks
    /// that this call has not begun one yet.
    sweep: Option<host::Task>,
}

impl Navigator {
    /// Restores the index persisted by the last clean exit. The storage copy
    /// is trusted only when the last exit wrote its marker (`clean-exit`, see
    /// [`Navigator::deactivate`]). The marker is *not* consumed: it says the
    /// stored copy is complete as of its last write, which stays true across
    /// restarts (the next write replaces both). A crash before the first
    /// write of a session leaves no marker, so the next start discards the
    /// copy. Entries are re-proven by reading the XML, so a copy that is a
    /// little stale only costs a re-read, never a wrong jump.
    fn load_index(&mut self) {
        let clean = matches!(host::storage::get(CLEAN_KEY), Ok(Some(v)) if v == "1");
        if !clean {
            return;
        }
        let Ok(Some(json)) = host::storage::get(INDEX_KEY) else { return };
        let Ok(saved) = serde_json::from_str::<SavedIndex>(&json) else { return };
        let now = Instant::now();
        for (root, entries) in saved.roots {
            self.xml_index
                .insert(root, entries.into_iter().map(|(ns, paths)| (ns, (now, Some(paths)))).collect());
        }
    }

    /// Persists the index for the next start. Called when the user switches
    /// projects (a file of another root opened, see [`Navigator::on_file_opened`])
    /// and from [`Navigator::deactivate`] on a clean exit (disable, unload,
    /// idle reclaim, IDE shutdown) — never after a crash, whose trap ends the
    /// plugin thread without either. Entries are kept as paths only; the next
    /// session re-proves each by reading the XML.
    fn save_index(&self) {
        let mut saved = SavedIndex::default();
        for (root, entries) in &self.xml_index {
            let hits: BTreeMap<String, Vec<String>> = entries
                .iter()
                .filter_map(|(ns, (_, paths))| paths.as_ref().map(|p| (ns.clone(), p.clone())))
                .collect();
            if !hits.is_empty() {
                saved.roots.insert(root.clone(), hits);
            }
        }
        if saved.roots.is_empty() {
            // Nothing worth keeping: drop any older copy.
            let _ = host::storage::delete(INDEX_KEY);
            return;
        }
        if let Ok(json) = serde_json::to_string(&saved) {
            let _ = host::storage::set(INDEX_KEY, &json);
        }
    }

    /// A file of another project root opened than the last one seen: the user
    /// has switched projects (or closed the previous one), so its index is
    /// persisted now — no IDE exit needed. (The marker only ever says "the
    /// storage copy is complete as of the last write", so writing it here is
    /// right: a later crash just costs the unsaved tail.)
    fn on_file_opened(&mut self, path: &str) {
        let root = project_of(path).and_then(|p| p.root().ok());
        // The first file of a session only records the root; a real switch
        // (from a root seen before) is what saves.
        let switched = self.last_root.is_some() && root != self.last_root;
        self.last_root = root;
        if switched && !self.xml_index.is_empty() {
            self.save_index();
            let _ = host::storage::set(CLEAN_KEY, "1");
        }
    }

    /// Whether `namespace` may be resolved from scratch during the editor call
    /// running now (`call_links`'s gate): a fresh lookup costs files + maybe a
    /// project search, so only [`MAX_CALL_LOOKUPS`] are spent per call — the
    /// rest miss until a later call, which finds the earlier ones cached (an
    /// index entry, hit or miss, answers without a search and is not counted;
    /// the XML-side lookups of `links` are capped by [`MAX_OTHER_MAPPERS`]
    /// instead and never consult this budget).
    fn lookup_budgeted(&mut self, project: &Project, namespace: &str) -> bool {
        if let Ok(root) = project.root()
            && let Some(entry) = self.xml_index.get(&root).and_then(|m| m.get(namespace))
            && entry.0.elapsed() < INDEX_TTL
        {
            return true;
        }
        if self.call_lookups >= MAX_CALL_LOOKUPS {
            return false;
        }
        self.call_lookups += 1;
        true
    }

    /// The XMLs mapping `namespace`: the cached paths while they still map it
    /// (reading them tells), else the XMLs named like the interface
    /// (`UserMapper.xml`, which the project index answers), else a search for
    /// its `namespace="…"`. A namespace may be split over several files — the
    /// generator's output in `mapper/`, hand-written statements appended in
    /// `mapper/extend/` — and all of them are returned, so statements in the
    /// later files resolve too. The search reads the project's XML files and
    /// can outlast an editor call's deadline in a large project, so it is the
    /// last resort, and only a miss is looked up again after [`INDEX_TTL`].
    fn xml_for(&mut self, project: &Project, namespace: &str) -> Vec<(String, MapperXml)> {
        self.xml_for_bounded(project, namespace, false)
    }

    /// The parsed contents of the XML at `path`, read through `project`.
    /// The text is always read (so an edited or unsaved file is never served
    /// stale), but it is parsed only when it changed since the last read:
    /// parsing a mapper XML costs milliseconds, and a class calling one
    /// mapper dozens of times would spend the editor call's whole budget on
    /// it (the IDE then drops every marker of the file).
    ///
    /// The cache is a separate argument, not `self`, so a caller may hold the
    /// background task's handle while reading.
    fn read_cached(cache: &mut BTreeMap<String, CachedXml>, project: &Project, path: &str) -> Option<MapperXml> {
        let text = project.read_file(path).ok()?;
        let fingerprint = fingerprint(&text);
        let xml = match cache.get(path) {
            Some(cached) if cached.fingerprint == fingerprint => cached.xml.clone(),
            _ => {
                let xml = parse_xml(&text);
                if cache.len() >= MAX_PARSED {
                    // A long session in many projects: drop the lot rather
                    // than grow without bound (the next read parses again).
                    cache.clear();
                }
                cache.insert(path.to_owned(), CachedXml { fingerprint, xml: xml.clone() });
                xml
            }
        };
        Some(xml)
    }

    /// Whether the XML declares `namespace`.
    fn declares(xml: &MapperXml, namespace: &str) -> bool {
        xml.namespace.as_ref().is_some_and(|n| n.name == namespace)
    }

    /// Whether the background sweep was cancelled by the user.
    fn sweep_cancelled(&self) -> bool {
        self.sweep.as_ref().is_some_and(|t| t.is_cancelled())
    }

    /// Drops the parsed XML of a changed file: the cache holds the parse of
    /// a text, and an edited file has a new text. The next read parses it
    /// again.
    fn invalidate(&mut self, path: &str) {
        if self.parsed.remove(path).is_some() {
            return;
        }
        // The event may name the file relative to its project root.
        let keys: Vec<String> = self
            .parsed
            .keys()
            .filter(|key| key.ends_with(path) || path.ends_with(key.as_str()))
            .cloned()
            .collect();
        for key in keys {
            self.parsed.remove(&key);
        }
    }

    /// [`xml_for`](Self::xml_for), with `budgeted` set for the statement-call
    /// path: a fresh lookup there (files + maybe a project search) also spends
    /// the editor call's [`MAX_CALL_LOOKUPS`] budget, so a Java file calling
    /// many unknown namespaces cannot run the call out of its deadline. The
    /// XML-side lookups (`links`/`anchor_target`) are already capped by
    /// [`MAX_OTHER_MAPPERS`] and pass `false`.
    fn xml_for_bounded(&mut self, project: &Project, namespace: &str, budgeted: bool) -> Vec<(String, MapperXml)> {
        let Ok(root) = project.root() else { return Vec::new() };
        // The indexed entry, copied out: the index is borrowed only for the
        // lookup, not while the XMLs are read.
        let indexed = self
            .xml_index
            .get(&root)
            .and_then(|m| m.get(namespace))
            .map(|(at, paths)| (at.elapsed(), paths.clone()));
        match indexed {
            Some((_, Some(paths))) => {
                let mut hits = Vec::new();
                for path in &paths {
                    if let Some(xml) = Self::read_cached(&mut self.parsed, project, path)
                        && Self::declares(&xml, namespace)
                    {
                        hits.push((path.clone(), xml));
                    }
                    // A file moved, died or now declares another namespace:
                    // the remaining cached ones are still returned, the whole
                    // entry is looked up afresh below when any is lost.
                }
                if hits.len() == paths.len() {
                    return hits;
                }
                // A cached file was lost: look it up afresh below (a re-read
                // is cheap, and the fresh lookup also rediscovers the file
                // that changed).
            }
            Some((age, None)) if age < INDEX_TTL => {
                return Vec::new();
            }
            _ => {}
        }
        // Reaching here means a fresh lookup (files + maybe a search). On the
        // statement-call path one also spends the call's lookup budget: the
        // rest miss until a later call finds them cached.
        if budgeted && !self.lookup_budgeted(project, namespace) {
            return Vec::new();
        }
        // A fresh lookup reads the project's files and may run a project-wide
        // search — in a large workspace (hundreds of module roots) the search
        // alone can outlast an editor call's deadline, and the deadline trap
        // kills the plugin *before* the other-projects sweep below ever begins
        // its task. So the task is begun here, before any fresh work, and the
        // sweep below reuses it. A call that never reaches a fresh lookup
        // (cache hits, budgeted-out misses) never begins a task.
        if self.sweep.is_none() {
            self.sweep = Some(host::begin_task("Scanning mapper XMLs", true));
        }
        let simple = namespace.rsplit('.').next().unwrap_or(namespace);
        // A Java name only: anything else would be read as a glob.
        let named = if !simple.is_empty() && simple.chars().all(ident) {
            project.find_files(&format!("**/{simple}.xml"), MAX_MAPPERS).unwrap_or_default()
        } else {
            Vec::new()
        };
        // Every candidate declaring the namespace is kept: a namespace may be
        // split over several files (`mapper/` + `mapper/extend/`), and
        // statements of the later ones resolve only if all are read.
        let mut hit: Vec<(String, MapperXml)> = Vec::new();
        let proven = |path: &str, hit: &mut Vec<(String, MapperXml)>, parsed: &mut BTreeMap<String, CachedXml>| {
            if let Some(xml) = Self::read_cached(parsed, project, path)
                && Self::declares(&xml, namespace)
            {
                hit.push((path.to_owned(), xml));
            }
        };
        for path in &named {
            proven(path, &mut hit, &mut self.parsed);
        }
        if hit.is_empty() && !self.sweep_cancelled() {
            if let Ok(found) = project.search_text(&namespace_query(namespace), MAX_MAPPERS) {
                let mut paths: Vec<&str> = found.matches.iter().map(|m| m.location.path.as_str()).collect();
                paths.dedup();
                for path in &paths {
                    proven(path, &mut hit, &mut self.parsed);
                }
            }
        }
        // A workspace group's modules are sibling roots: an XML mapper lives in
        // the module holding the resources (`quartz-web`), its callers in
        // another (`quartz`). `read_file` reaches any open project's file, so
        // when the file's own project has no XML for the namespace, look in the
        // other open projects — files first, then the search, as above.
        if hit.is_empty() && !self.sweep_cancelled() {
            hit = self.xml_in_other_projects(&root, namespace, project);
        }
        // The lookup resolved (or missed): drop the task — a later call
        // answering from the index holds none, and one needing a fresh lookup
        // begins its own. (The host ends every task when the call ends anyway;
        // this only tidies sooner.)
        self.sweep = None;
        let index = self.xml_index.entry(root).or_default();
        if index.len() >= MAX_INDEXED {
            index.retain(|_, (at, _)| at.elapsed() < INDEX_TTL);
        }
        let paths: Option<Vec<String>> =
            (!hit.is_empty()).then(|| hit.iter().map(|(path, _)| path.clone()).collect());
        index.insert(namespace.to_owned(), (Instant::now(), paths));
        hit
    }

    /// The namespace's XML in an open project other than `root`: a workspace
    /// group's modules are sibling roots, and a mapper XML lives beside the
    /// resources of its module while its callers sit in another. Each other
    /// project is tried as `xml_for` does — the XML named like the namespace's
    /// simple name, then a namespace search — and results cache per root (the
    /// caller indexes the found path under `root`, so a later call answers from
    /// there without looking here again).
    ///
    /// A group may hold hundreds of module roots, far past an editor call's
    /// deadline, so the sweep runs under a background task: beginning it lifts
    /// the running call's budget to the background one, and reporting progress
    /// keeps it alive — the caller drops the answer after its soft deadline,
    /// but the instance survives and the results stay cached, so the next call
    /// answers from the index. Roots are tried nearest first: siblings sharing
    /// the caller's path prefix (the modules of the same group), then the rest.
    /// Every sweep also pre-indexes the other roots' mapper XMLs (`$swept`),
    /// so later namespaces in the same file resolve without any search.
    fn xml_in_other_projects(
        &mut self,
        root: &str,
        namespace: &str,
        project: &Project,
    ) -> Vec<(String, MapperXml)> {
        // The sweep runs under the task `xml_for_bounded` began for this
        // call's fresh lookup (a task begun here is just as good — either way
        // this call runs under the background budget).
        let mut roots: Vec<String> = host::projects()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.root().ok())
            .filter(|r| r != root)
            .collect();
        if roots.is_empty() {
            return Vec::new();
        }
        // Nearest first — a group's modules share the caller's path prefix
        // (`F:\git\vp\quartz` before `F:\git\vp\other`). A sweep lives within
        // one editor call only (the task ends with it), so every sweep is
        // fresh and sorts.
        roots.sort_by_key(|r| std::cmp::Reverse(common_prefix_len(root, r)));
        // The task that lets this call outlast the editor deadline: begun by
        // the first fresh lookup of this call (`xml_for_bounded`), reused here
        // for the sweep, and dropped (ending it) when the sweep is done or
        // cancelled — or with the call itself, which ends every task it began.
        // The task is borrowed from `self.sweep` while the XMLs are read
        // through `self.parsed`: two different fields, so the two borrows do
        // not conflict.
        let total = roots.len() as u32;
        if self.sweep.is_none() {
            self.sweep = Some(host::begin_task("Scanning mapper XMLs", true));
        }
        let task = self.sweep.as_ref().expect("task begun just now");
        let simple = namespace.rsplit('.').next().unwrap_or(namespace);
        let named = if !simple.is_empty() && simple.chars().all(ident) {
            format!("**/{simple}.xml")
        } else {
            String::new()
        };
        let query = namespace_query(namespace);
        let mut answer: Vec<(String, MapperXml)> = Vec::new();
        let mut swept = 0u32;
        for other_root in &roots {
            if task.is_cancelled() {
                break;
            }
            let Some(other) =
                host::projects().ok().and_then(|ps| ps.into_iter().find(|p| p.root().ok().as_deref() == Some(other_root.as_str())))
            else {
                continue;
            };
            let mut hits: Vec<(String, MapperXml)> = Vec::new();
            if !named.is_empty() {
                for p in other.find_files(&named, MAX_MAPPERS).unwrap_or_default() {
                    // The caller's project reads the sibling module's file
                    // (a workspace group lets it), so the read goes through
                    // `project` and not `other`.
                    if let Some(xml) = Self::read_cached(&mut self.parsed, project, &p)
                        && Self::declares(&xml, namespace)
                    {
                        hits.push((p, xml));
                    }
                }
            }
            if hits.is_empty()
                && let Ok(found) = other.search_text(&query, MAX_MAPPERS)
            {
                let mut paths: Vec<String> = found.matches.iter().map(|m| m.location.path.clone()).collect();
                paths.dedup();
                for path in paths {
                    if let Some(xml) = Self::read_cached(&mut self.parsed, project, &path)
                        && Self::declares(&xml, namespace)
                    {
                        hits.push((path, xml));
                    }
                }
            }
            swept += 1;
            task.report(swept, Some(total), Some(other_root.as_str()));
            if !hits.is_empty() {
                answer.extend(hits);
                break;
            }
        }
        if !answer.is_empty() || swept >= total || task.is_cancelled() {
            // Sweep done (or the user stopped it): drop the task; the next
            // call's fresh lookup begins a new one.
            self.sweep = None;
        }
        answer
    }

    /// The interface `namespace` names. A Java interface is found at
    /// `**/com/acme/UserMapper.java`; a Kotlin one may live outside a
    /// package-named directory or in a differently named file, so it is tried
    /// by its file name first, then through a project search (cached per root
    /// like the XML side, see `xml_for`).
    fn interface_for(&mut self, project: &Project, namespace: &str) -> Option<(String, MapperInterface)> {
        // A Java name only: anything else would be read as a glob.
        if namespace.is_empty() || !namespace.chars().all(|c| ident(c) || c == '.') {
            return None;
        }
        let rel = format!("**/{}.java", namespace.replace('.', "/"));
        let java = project.find_files(&rel, 1).ok().and_then(|paths| paths.into_iter().next());
        if let Some(path) = java
            && let Ok(text) = project.read_file(&path)
        {
            let mapper = parse_java(&text);
            if mapper.name.as_deref() == Some(namespace) {
                return Some((path, mapper));
            }
        }
        let read = |path: &str| {
            kotlin::parse(&project.read_file(path).ok()?)
                .into_iter()
                .find(|mapper| mapper.name.as_deref() == Some(namespace))
        };
        let simple = namespace.rsplit('.').next()?;
        let paths = project.find_files(&format!("**/{simple}.kt"), MAX_MAPPERS).unwrap_or_default();
        let resolve = |path: String| {
            let mapper = read(&path)?;
            Some((path, mapper))
        };
        if let Some(found) = paths.into_iter().find_map(resolve) {
            return Some(found);
        }
        let root = project.root().ok()?;
        match self.kotlin_index.get(&root).and_then(|m| m.get(namespace)) {
            Some((_, Some(path))) => {
                if let Some(mapper) = read(path) {
                    return Some((path.clone(), mapper));
                }
            }
            Some((at, None)) if at.elapsed() < INDEX_TTL => return None,
            _ => {}
        }
        if project.find_files("**/*.kt", 1).ok()?.is_empty() {
            return None;
        }
        let name = simple.replace('$', "\\$");
        let query = TextQuery {
            pattern: format!(r"\binterface\s+`?{name}`?\b"),
            regex: true,
            case_sensitive: true,
            include: vec!["**/*.kt".into()],
            ..Default::default()
        };
        let search = project.search_text(&query, MAX_MAPPERS).ok()?;
        let paths: BTreeSet<_> = search.matches.into_iter().map(|m| m.location.path).collect();
        let hit = paths.into_iter().find_map(resolve);
        let index = self.kotlin_index.entry(root).or_default();
        if index.len() >= MAX_INDEXED {
            index.retain(|_, (at, _)| at.elapsed() < INDEX_TTL);
        }
        index.insert(namespace.to_owned(), (Instant::now(), hit.as_ref().map(|(path, _)| path.clone())));
        hit
    }

    /// The mapper interface a *simple* type name declares: a service writes
    /// `private UserMapper userMapper;` with the import elsewhere, so the
    /// file holding the call cannot spell the interface's package. Found by
    /// file name (`**/UserMapper.java`, one `find_files` call — a Kotlin
    /// interface likewise at `**/UserMapper.kt`), proven by reading: the file
    /// must declare an interface of exactly that simple name with methods,
    /// whose FQN becomes the namespace. Ambiguous imports (two same-named
    /// interfaces in different packages) resolve to the first file the
    /// project returns — best effort, and wrong only where the code itself
    /// does not compile.
    fn interface_for_simple(&mut self, project: &Project, simple: &str) -> Option<(String, MapperInterface)> {
        // A Java identifier only: anything else would be read as a glob.
        if simple.is_empty() || !simple.chars().all(ident) {
            return None;
        }
        // Proven by reading: an interface of exactly this simple name, with
        // methods (a non-mapper `class UserMapper` or a method-less one is
        // not what a call site means).
        let proven = |name: &Option<String>, has_methods: bool| {
            name.as_deref().and_then(|ns| ns.rsplit('.').next()).is_some_and(|tail| tail == simple) && has_methods
        };
        let paths = project.find_files(&format!("**/{simple}.java"), MAX_MAPPERS).unwrap_or_default();
        for path in &paths {
            let Ok(text) = project.read_file(path) else { continue };
            let mapper = parse_java(&text);
            if !proven(&mapper.name, !mapper.methods.is_empty()) {
                continue;
            }
            return Some((path.clone(), mapper));
        }
        // A Kotlin interface may sit in a file named like it, as the XML
        // side finds one (`interface_for`'s file-name fallback).
        let paths = project.find_files(&format!("**/{simple}.kt"), MAX_MAPPERS).unwrap_or_default();
        for path in &paths {
            let Ok(text) = project.read_file(path) else { continue };
            for mapper in kotlin::parse(&text) {
                if proven(&mapper.name, !mapper.methods.is_empty()) {
                    return Some((path.clone(), mapper));
                }
            }
        }
        None
    }

    /// Where `resultMap="…"` / `<include refid="…">` / `<association
    /// select="…">` points: a `<resultMap id>`, `<sql id>` or statement id in
    /// one of this namespace's files, or in the mapper a `namespace.id` prefix
    /// names (ids never hold dots, so the last segment is the id). A namespace
    /// split over several files is searched whole, whichever file holds the id.
    fn anchor_target(
        &mut self,
        project: &Project,
        doc: &Document,
        xml: &MapperXml,
        here_ns: &str,
        name: &str,
        family: Family,
    ) -> Option<Location> {
        let (ns, id) = name.rsplit_once('.').map_or((here_ns, name), |(ns, id)| (ns, id));
        let pick = |xml: &MapperXml, path: String| {
            let ids = match family {
                Family::ResultMap => &xml.result_maps,
                Family::Sql => &xml.sql_fragments,
                Family::Statement => &xml.statements,
            };
            ids.iter().find(|n| n.name == id).map(|n| Location { path, range: n.range })
        };
        if ns == here_ns {
            return pick(xml, doc.path.clone());
        }
        // Each other mapper is a project search: a file naming thousands of them
        // resolves the first few rather than running out of time.
        if !self.other_mappers.contains(ns) {
            if self.other_mappers.len() >= MAX_OTHER_MAPPERS {
                return None;
            }
            self.other_mappers.insert(ns.to_owned());
        }
        self.xml_for(project, ns).into_iter().find_map(|(path, other)| pick(&other, path))
    }

    /// The class (or interface, enum, record) `resultType="…"` / `type="…"` /
    /// `ofType="…" / `javaType="…"` names: its declaration in the project. A
    /// fully qualified name is found at `**/com/acme/User.java`; a bare name
    /// (a `typeAlias` or an unqualified class in the same package) is searched
    /// as `**/User.java` and proven by reading the file (several unrelated
    /// packages may hold a `User`). The `types` cache bounds a file naming
    /// many types: [`MAX_TYPES`] fresh lookups per editor call, the rest miss
    /// (each lookup is a project search).
    fn type_for(&mut self, project: &Project, name: &str) -> Option<(String, Range)> {
        // A Java name only: anything else would be read as a glob.
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| ident(c) || c == '.') {
            return None;
        }
        // A JDK/runtime class (`java.util.HashMap`) has no project source:
        // skip before the dotted glob, and before the miss would spend the
        // bare-name budget a following project class still needs.
        if name.contains('.') && JDK_PACKAGES.iter().any(|p| name.starts_with(p)) {
            return None;
        }
        let simple = name.rsplit('.').next().unwrap_or(name);
        let verify = |text: &str, path: &str| -> Option<(String, Range)> {
            let decl = type_declaration(text, simple)?;
            Some((path.to_owned(), decl))
        };
        let mut paths = Vec::new();
        if name.chars().all(|c| ident(c) || c == '.') && name.contains('.') {
            let rel = format!("**/{}.java", name.replace('.', "/"));
            paths.extend(project.find_files(&rel, 1).unwrap_or_default());
        }
        if paths.is_empty() {
            // A bare name, or an FQN whose file is not where the package says:
            // search the project for files named like the class.
            if self.types.len() >= MAX_TYPES {
                return None;
            }
            self.types.insert(name.to_owned());
            paths.extend(project.find_files(&format!("**/{simple}.java"), MAX_MAPPERS).unwrap_or_default());
        }
        // Read each candidate until one really declares the type (a bare name
        // may match several unrelated classes; the first to declare it wins).
        for path in paths {
            if let Ok(text) = project.read_file(&path)
                && let Some(decl) = verify(&text, &path)
            {
                return Some(decl);
            }
        }
        None
    }

    /// Where the property `name` of the Java type `owner` is declared: its
    /// field or getter in the type's file (see [`type_for`] for how the file
    /// is found). The members of one class are read once per editor call
    /// (`members`), so a resultMap with a dozen properties reads its class
    /// once.
    fn member_for(&mut self, project: &Project, owner: &str, name: &str) -> Option<Location> {
        let (path, members) = if let Some((path, members)) = self.members.get(owner) {
            (path.clone(), members.clone())
        } else {
            if self.members.len() >= MAX_TYPES {
                return None;
            }
            let (path, _) = self.type_for(project, owner)?;
            let text = project.read_file(&path).ok()?;
            let members = class_members(&text, owner.rsplit('.').next().unwrap_or(owner));
            self.members.insert(owner.to_owned(), (path.clone(), members.clone()));
            (path, members)
        };
        let hit = members.iter().find(|m| m.name == name)?;
        Some(Location { path, range: hit.range })
    }

    /// Inside `@ResultMap("…")`: the known result-map ids — `@Results(id =
    /// "…")` in this file, plus the XML mapper's `<resultMap>` ids. `None`
    /// when the cursor is not on a `@ResultMap` id.
    fn result_map_completion(&mut self, doc: &Document, at: Position) -> Option<Vec<CompletionItem>> {
        let cursor = offset(&doc.text, at)?;
        let before = &doc.text[..cursor];
        let java = parse_java(&doc.text);
        // A closed string: the recorded id range. Otherwise (still typing) the
        // `@ResultMap("` prefix on the cursor's line.
        let typed: &str = if let Some(hit) = java.result_refs.iter().find(|r| contains(r.name.range, at)) {
            &doc.text[offset(&doc.text, hit.name.range.start)?..cursor]
        } else {
            let line_start = before.rfind('\n').map_or(0, |i| i + 1);
            let line = &before[line_start..];
            let rel = line.rfind("ResultMap(\"")?;
            let prev = line[..rel].chars().next_back()?;
            if prev != '@' && prev != '.' {
                return None;
            }
            let typed = &line[rel + 11..];
            if !typed.chars().all(|c| ident(c) || c == '.' || c == '-') {
                return None;
            }
            typed
        };
        let start = replace_start(at, typed)?;
        let mut ids: Vec<String> = java.result_ids.iter().map(|(_, d)| d.name.clone()).collect();
        if let Some(project) = project_of(&doc.path)
            && let Some(name) = &java.name
        {
            for (_, xml) in self.xml_for(&project, name) {
                ids.extend(xml.result_maps.iter().map(|m| m.name.clone()));
            }
        }
        ids.sort();
        ids.dedup();
        Some(
            ids.into_iter()
                .filter(|id| id.starts_with(typed))
                .map(|id| CompletionItem {
                    replace: Some(Range::new(start, at)),
                    ..CompletionItem::new(&id, CompletionKind::Value)
                })
                .collect(),
        )
    }

    /// Pairs of (name in this document, target location) for `doc`.
    fn links(&mut self, doc: &Document) -> Vec<(Named, Location, String)> {
        let Some(project) = project_of(&doc.path) else { return Vec::new() };
        // A new editor call: the bounded fresh lookups may be spent again.
        self.call_lookups = 0;
        self.call_site_lookups = 0;
        if doc.language == "xml" {
            let xml = parse_xml(&doc.text);
            let Some(ns) = xml.namespace.clone() else { return Vec::new() };
            let mut out = Vec::new();
            // `<mapper namespace>` → the interface; statement ids → methods.
            if let Some((path, mapper)) = self.interface_for(&project, &ns.name) {
                let simple = ns.name.rsplit('.').next().unwrap_or(&ns.name).to_owned();
                if let Some(decl) = mapper.decl {
                    out.push((
                        ns.clone(),
                        Location { path: path.clone(), range: decl.range },
                        format!("interface {simple}"),
                    ));
                }
                out.extend(xml.statements.iter().filter_map(|s| {
                    let (m, _) = mapper.methods.iter().find(|(m, _)| m.name == s.name)?;
                    let tip = format!("{simple}.{}()", m.name);
                    Some((s.clone(), Location { path: path.clone(), range: m.range }, tip))
                }));
            }
            // resultMap / sql references resolve even when the interface is missing.
            self.other_mappers.clear();
            for r in xml.result_map_refs.iter().chain(xml.extends_refs.iter()) {
                if let Some(target) = self.anchor_target(&project, doc, &xml, &ns.name, &r.name, Family::ResultMap) {
                    out.push((r.clone(), target, format!("resultMap {}", r.name)));
                }
            }
            for r in &xml.include_refs {
                if let Some(target) = self.anchor_target(&project, doc, &xml, &ns.name, &r.name, Family::Sql) {
                    out.push((r.clone(), target, format!("sql {}", r.name)));
                }
            }
            // `resultType=` / `type=` / `ofType=` / `javaType=` → the Java
            // class. Each fresh lookup is a project search (see `type_for`),
            // so a mapper naming many unknown types resolves the first few.
            self.types.clear();
            self.members.clear();
            for t in &xml.type_refs {
                if let Some((path, decl)) = self.type_for(&project, &t.name) {
                    let simple = t.name.rsplit('.').next().unwrap_or(&t.name).to_owned();
                    out.push((t.clone(), Location { path, range: decl }, format!("class {simple}")));
                }
            }
            // `property="…"` → the field or getter of the owning type: the
            // enclosing `<resultMap type>` / statement `parameterType` /
            // `<association ofType>` class (the same `types` budget bounds
            // the member reads; a class file is read once for all its
            // properties through `member_cache`).
            for (p, owner) in xml.properties.iter().zip(&xml.property_owners) {
                let Some(owner) = owner else { continue };
                let Some(target) = self.member_for(&project, owner, &p.name) else { continue };
                out.push((p.clone(), target, format!("{owner}.{}", p.name)));
            }
            // OGNL (`<if test="name != null">`, `<foreach collection="ids">`,
            // `<bind value="…">`): the expression's first identifier names a
            // property of the statement's parameter type (or the enclosing
            // resultMap's). The link sits on the identifier itself, not the
            // whole expression.
            for (e, owner) in xml.ognl_refs.iter().zip(&xml.ognl_owners) {
                let Some(owner) = owner else { continue };
                let Some((at, seg)) = ognl_root(&e.name) else { continue };
                let Some(target) = self.member_for(&project, owner, &seg) else { continue };
                let start = Position::new(e.range.start.line, e.range.start.character + at as u32);
                let root = Named { name: seg.clone(), range: Range::new(start, Position::new(start.line, start.character + seg.chars().count() as u32)) };
                out.push((root, target, format!("{owner}.{seg}")));
            }
            // Nested statement calls (`<association select="ns.other">`) → the
            // other statement's `id`.
            for s in &xml.select_refs {
                if let Some(target) = self.anchor_target(&project, doc, &xml, &ns.name, &s.name, Family::Statement) {
                    out.push((s.clone(), target, format!("select {}", s.name)));
                }
            }
            // Gutter arrows read top-down: the namespace marker precedes the statements'.
            out.sort_by_key(|a| a.0.range.start);
            out
        } else {
            let interfaces = match doc.language.as_str() {
                "kotlin" => kotlin::parse(&doc.text).into_iter().filter(|m| !m.methods.is_empty()).collect(),
                "java" => vec![parse_java(&doc.text)],
                _ => Vec::new(),
            };
            let mut out: Vec<_> = interfaces.into_iter().flat_map(|mapper| self.interface_links(doc, &project, mapper)).collect();
            // Typed calls (`userMapper.findById(id)`) in an ordinary class:
            // the method name jumps straight to the XML statement. A mapper
            // interface's own file has no declarations and matches nothing.
            out.extend(self.call_site_links(doc, &project));
            out
        }
    }

    /// The typed call sites of an ordinary class, resolved: the receiver's
    /// declared type in the same file (`UserMapper userMapper;` — a field, a
    /// parameter or a local) names the mapper interface, the interface's
    /// namespace resolves through `xml_for` (all of its files), and the
    /// method's statement is the first id matching in them. The link sits on
    /// the called method's name, so Ctrl+click jumps straight to the XML — no
    /// detour through Mapper.java.
    ///
    /// The per-call state is bounded like `call_links`'s: the types resolved
    /// from scratch spend [`MAX_CALL_SITES`] (each reads the interface file),
    /// and each namespace's XMLs resolve once per call into `resolved`. A type
    /// that names no interface with methods (or no statement for the method)
    /// links nothing — inference is best effort, never wrong.
    fn call_site_links(&mut self, doc: &Document, project: &Project) -> Vec<(Named, Location, String)> {
        if self.call_site_lookups >= MAX_CALL_SITES {
            return Vec::new();
        }
        let decls = match doc.language.as_str() {
            "java" => java_declarations(&doc.text),
            "kotlin" => kotlin_declarations(&doc.text),
            _ => return Vec::new(),
        };
        let mut out = Vec::new();
        let mut resolved: BTreeMap<String, Vec<(String, MapperXml)>> = BTreeMap::new();
        for site in parse_call_sites(&doc.text) {
            // The receiver's last segment is the declared name (`this.` and
            // longer chains reduce; a plain name is itself). The declaration
            // visible at the call — same-named parameters of different methods
            // stay independent.
            let Some(declared) = site.receiver.rsplit('.').next() else { continue };
            let Some(d) = visible_declaration(&decls, declared, site.range.start) else { continue };
            let type_name = d.type_name.as_str();
            let xmls = match resolved.get(type_name) {
                Some(xmls) => xmls.clone(),
                None => {
                    // The type must be a mapper interface in this project —
                    // found like the XML side finds one (by package path,
                    // Kotlin fallbacks), its namespace being the interface's
                    // name. A declared type is usually the simple name (the
                    // import is elsewhere), so a dotted candidate is proven by
                    // its simple part and a simple one accepted as the FQN's
                    // tail — `UserMapper` matches `com.acme.UserMapper`, never
                    // `com.acme.other.UserMapper` of the same read (the first
                    // whose simple name equals the declaration wins). Fresh
                    // lookups spend the per-call budget.
                    if self.call_site_lookups >= MAX_CALL_SITES {
                        break;
                    }
                    self.call_site_lookups += 1;
                    // A simple type (the common shape — the import is
                    // elsewhere) resolves by file name only: `interface_for`'s
                    // Kotlin fallbacks end in a project search that a simple
                    // name can never satisfy (its files parse to the FQN), so
                    // it is tried first for a dotted name only.
                    let mapper = if type_name.contains('.') {
                        self.interface_for(project, type_name).or_else(|| self.interface_for_simple(project, type_name.rsplit('.').next().unwrap_or(type_name)))
                    } else {
                        self.interface_for_simple(project, type_name)
                    };
                    let Some((_, mapper)) = mapper else { continue };
                    let Some(ns) = mapper.name.clone() else { continue };
                    if mapper.methods.is_empty() {
                        continue;
                    }
                    let xmls = self.xml_for_bounded(project, &ns, true);
                    resolved.insert(type_name.to_owned(), xmls.clone());
                    xmls
                }
            };
            let hit = xmls.iter().find_map(|(path, xml)| {
                xml.statements.iter().find(|st| st.name == site.name).map(|st| (path, st))
            });
            let Some((path, target)) = hit else { continue };
            let file = path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned();
            out.push((Named { name: site.name, range: site.range }, Location { path: path.clone(), range: target.range }, format!("{file}: {}", target.name)));
        }
        out
    }

    /// The interface links of one parsed mapper interface: its methods to the
    /// XML statements, `@ResultMap` to the `@Results`/`<resultMap>` it names.
    /// A namespace may be split over several XMLs (`mapper/` + the
    /// generator-era hand-written `mapper/extend/`), so the method's statement
    /// is looked up in all of them — each method's arrow points at the file
    /// that really defines it.
    fn interface_links(
        &mut self,
        doc: &Document,
        project: &Project,
        mapper: MapperInterface,
    ) -> Vec<(Named, Location, String)> {
        let Some(name) = mapper.name.as_ref() else { return Vec::new() };
        let simple = name.rsplit('.').next().unwrap_or(name).to_owned();
        // `@ResultMap("…")`: the `@Results(id = "…")` in this file when
        // present, else the XML mapper's `<resultMap>`. Needs no XML for
        // pure-annotation mappers.
        let xmls = self.xml_for(project, name);
        let mut out: Vec<(Named, Location, String)> = Vec::new();
        for r in &mapper.result_refs {
            if let Some((method, def)) = mapper.result_ids.iter().find(|(_, d)| d.name == r.name.name) {
                let (m, _) = &mapper.methods[*method];
                out.push((
                    r.name.clone(),
                    Location { path: doc.path.clone(), range: def.range },
                    format!("{simple}.{}(): {}", m.name, def.name),
                ));
            } else if let Some((path, def)) = xmls.iter().find_map(|(path, xml)| {
                xml.result_maps.iter().find(|m| m.name == r.name.name).map(|def| (path, def))
            }) {
                let file = path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned();
                out.push((
                    r.name.clone(),
                    Location { path: path.clone(), range: def.range },
                    format!("{file}: {}", def.name),
                ));
            }
        }
        for (m, _) in mapper.methods {
            // The statement may live in any of the namespace's files: the
            // first that defines it wins (ids are unique in a namespace).
            let hit = xmls.iter().find_map(|(path, xml)| {
                xml.statements.iter().find(|s| s.name == m.name).map(|s| (path, xml, s))
            });
            if let Some((path, _, s)) = hit {
                let file = path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned();
                out.push((m, Location { path: path.clone(), range: s.range }, format!("{file}: {}", s.name)));
            }
        }
        out
    }

    /// The user's call methods and receiver classes: the `callMethods` /
    /// `callClasses` settings' strings, falling back to [`CALL_METHODS`] /
    /// [`CALL_CLASSES`] when unset or malformed. `callMethods` set but empty
    /// disables the feature (nothing to match); `callClasses` set but empty
    /// disables the receiver check (any receiver counts, matching by name
    /// alone). Read once and kept until the settings change.
    fn load_call_methods(&mut self) -> (Vec<String>, Vec<String>) {
        if self.call_methods.is_none() {
            self.call_methods = Some(
                host::setting_string("callMethods")
                    .and_then(|v| parse_string_array(&v))
                    .unwrap_or_else(|| CALL_METHODS.iter().map(|m| (*m).to_owned()).collect()),
            );
        }
        if self.call_classes.is_none() {
            self.call_classes = Some(
                host::setting_string("callClasses")
                    .and_then(|v| parse_string_array(&v))
                    .unwrap_or_else(|| CALL_CLASSES.iter().map(|c| (*c).to_owned()).collect()),
            );
        }
        (
            self.call_methods.clone().unwrap_or_default(),
            self.call_classes.clone().unwrap_or_default(),
        )
    }

    /// Whether statement-call links may apply to `doc`: any Java file holding a
    /// `"` that is not a mapper interface (those are `links`'s job, and an
    /// interface method is never named by a string call).
    fn call_links_may_apply(&self, doc: &Document) -> bool {
        !doc.text.contains("interface ") && doc.text.contains('"')
    }

    /// The statement-call strings in an ordinary class, each linked to its XML
    /// statement's `id`: the `namespace.id` value splits on the last dot (a
    /// namespace may hold dots, an id never does), the namespace resolves through
    /// `xml_for` — a simple name like `userMapper` falls back to the tail match
    /// `xml_for` already does — and the id is looked up in the namespace's
    /// XMLs, which may be several (the id lives in whichever declares it).
    /// Calls whose namespace or id is missing resolve to nothing.
    fn call_links(&mut self, doc: &Document) -> Vec<(Named, Location, String)> {
        let Some(project) = project_of(&doc.path) else { return Vec::new() };
        // A new editor call: the bounded fresh lookups may be spent again.
        // (`line_markers`/`definition` call `links` first, which resets too —
        // resetting twice is what keeps whichever path reaches `xml_for`
        // bounded.)
        self.call_lookups = 0;
        let (methods, classes) = self.load_call_methods();
        let mut out = Vec::new();
        // Each namespace is resolved once per call, not once per call site:
        // a class calling one mapper dozens of times would otherwise resolve
        // (read and parse) that mapper dozens of times, outlasting the
        // editor call's deadline and making the IDE drop every marker.
        let mut resolved: BTreeMap<String, Vec<(String, MapperXml)>> = BTreeMap::new();
        for call in parse_calls(&doc.text, &methods, &classes) {
            let (value, s, e) = call.statement;
            let Some((ns, id)) = value.rsplit_once('.') else { continue };
            let entry = match resolved.get(ns) {
                Some(entry) => entry.clone(),
                None => {
                    let entry = self.xml_for_bounded(&project, ns, true);
                    resolved.insert(ns.to_owned(), entry.clone());
                    entry
                }
            };
            let hit = entry.iter().find_map(|(path, xml)| {
                xml.statements.iter().find(|st| st.name == id).map(|st| (path, st))
            });
            let Some((path, target)) = hit else { continue };
            let name = Named { name: id.to_owned(), range: Range::new(position(&doc.text, s), position(&doc.text, e)) };
            let file = path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned();
            out.push((name, Location { path: path.clone(), range: target.range }, format!("{file}: {}", target.name)));
        }
        out
    }
}

fn contains(r: Range, p: Position) -> bool {
    r.start <= p && p <= r.end
}

impl Providers for Navigator {
    fn line_markers(&mut self, doc: &Document) -> Vec<LineMarker> {
        let icon = if doc.language == "xml" { "implementing" } else { "implemented" };
        let mut links = self.links(doc);
        // Ordinary classes calling statements by name: their string literals
        // get the same gutter arrows as a mapper interface's methods.
        if matches!(doc.language.as_str(), "java" | "kotlin") && self.call_links_may_apply(doc) {
            links.extend(self.call_links(doc));
        }
        links
            .into_iter()
            .map(|(n, target, tip)| LineMarker {
                line: n.range.start.line,
                icon: Some(icon.into()),
                tooltip: format!("Go to {tip}"),
                target: Some(target),
            })
            .collect()
    }

    fn definition(&mut self, doc: &Document, at: Position) -> Vec<Location> {
        let mut out: Vec<Location> =
            self.links(doc).into_iter().filter(|(n, ..)| contains(n.range, at)).map(|(_, l, _)| l).collect();
        // Statement calls by name in ordinary classes: on the string literal,
        // jump to the XML statement's `id`.
        if matches!(doc.language.as_str(), "java" | "kotlin") && self.call_links_may_apply(doc) {
            out.extend(
                self.call_links(doc).into_iter().filter(|(n, ..)| contains(n.range, at)).map(|(_, l, _)| l),
            );
        }
        // `#{…}` / `${…}` in an annotation's SQL: the method's `@Param` or
        // parameter. Needs no XML: pure-annotation mappers work too. A dotted
        // path (`#{user.name}`) resolves by its first segment.
        if doc.language == "java" {
            let java = parse_java(&doc.text);
            for sql in &java.annotation_sql {
                let (_, params) = &java.methods[sql.method];
                for occ in &sql.params {
                    let first = occ.name.split('.').next().unwrap_or("");
                    if let Some(target) = params.iter().find(|p| p.name == first)
                        && contains(occ.range, at)
                    {
                        out.push(Location { path: doc.path.clone(), range: target.range });
                    }
                }
            }
        }
        out
    }

    fn completion(&mut self, doc: &Document, at: Position, _trigger: Option<&str>) -> Vec<CompletionItem> {
        if doc.language == "java" {
            if let Some(items) = self.result_map_completion(doc, at) {
                return items;
            }
            return annotation_param_completion(doc, at);
        }
        if doc.language != "xml" {
            return Vec::new();
        }
        let Some(cursor) = offset(&doc.text, at) else { return Vec::new() };
        let before = &doc.text[..cursor];
        let xml = parse_xml(&doc.text);
        let Some(ns) = xml.namespace.clone().map(|n| n.name) else { return Vec::new() };
        let Some(project) = project_of(&doc.path) else { return Vec::new() };
        let Some((_, mapper)) = self.interface_for(&project, &ns) else { return Vec::new() };
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        let line = &before[line_start..];
        // Inside `id="…` of a statement tag: the interface's unmapped methods.
        if let Some(i) = line.rfind("id=\"")
            && !line[i + 4..].contains('"')
            && STATEMENTS.iter().any(|t| line.contains(&format!("<{t}")))
        {
            let typed = &line[i + 4..];
            let Some(start) = replace_start(at, typed) else { return Vec::new() };
            return mapper
                .methods
                .iter()
                .filter(|(m, _)| m.name.starts_with(typed) && !xml.statements.iter().any(|s| s.name == m.name))
                .map(|(m, _)| CompletionItem {
                    replace: Some(Range::new(start, at)),
                    detail: Some(ns.rsplit('.').next().unwrap_or(&ns).into()),
                    ..CompletionItem::new(&m.name, CompletionKind::Method)
                })
                .collect();
        }
        // Inside `refid="…` of an `<include>`: this file's `<sql>` ids.
        if let Some(i) = line.rfind("refid=\"")
            && !line[i + 7..].contains('"')
            && line.contains("<include")
        {
            let typed = &line[i + 7..];
            let Some(start) = replace_start(at, typed) else { return Vec::new() };
            return xml
                .sql_fragments
                .iter()
                .filter(|s| s.name.starts_with(typed))
                .map(|s| CompletionItem {
                    replace: Some(Range::new(start, at)),
                    detail: Some("sql".into()),
                    ..CompletionItem::new(&s.name, CompletionKind::Variable)
                })
                .collect();
        }
        // After `#{`: the enclosing statement's parameters.
        if let Some(i) = before.rfind("#{")
            && !before[i..].contains('}')
        {
            let typed = &before[i + 2..];
            let here = position(&doc.text, cursor);
            let statement = xml.statements.iter().rev().find(|s| s.range.start < here);
            let Some((_, params)) = statement.and_then(|s| mapper.methods.iter().find(|(m, _)| m.name == s.name)) else {
                return Vec::new();
            };
            let Some(start) = replace_start(at, typed) else { return Vec::new() };
            return params
                .iter()
                .filter(|p| p.name.starts_with(typed))
                .map(|p| CompletionItem {
                    replace: Some(Range::new(start, at)),
                    ..CompletionItem::new(&p.name, CompletionKind::Variable)
                })
                .collect();
        }
        Vec::new()
    }
}

/// After `#{` / `${` inside an annotation SQL string: the method's parameters.
fn annotation_param_completion(doc: &Document, at: Position) -> Vec<CompletionItem> {
    let Some(cursor) = offset(&doc.text, at) else { return Vec::new() };
    let here = position(&doc.text, cursor);
    let java = parse_java(&doc.text);
    for sql in &java.annotation_sql {
        let (_, params) = &java.methods[sql.method];
        for s in sql.strings.iter().filter(|s| s.start <= here && here <= s.end) {
            let Some(start) = offset(&doc.text, s.start) else { continue };
            let seg = &doc.text[start..cursor];
            let mut token: Option<usize> = None;
            for t in ["#{", "${"] {
                if let Some(i) = seg.rfind(t) {
                    token = Some(token.map_or(i, |prev: usize| prev.max(i)));
                }
            }
            let Some(i) = token else { continue };
            let typed = &seg[i + 2..];
            if typed.contains('}') || !typed.chars().all(|c| ident(c) || c == '.') {
                continue;
            }
            let Some(start) = replace_start(at, typed) else { continue };
            return params
                .iter()
                .filter(|p| p.name.starts_with(typed))
                .map(|p| CompletionItem {
                    replace: Some(Range::new(start, at)),
                    ..CompletionItem::new(&p.name, CompletionKind::Variable)
                })
                .collect();
        }
    }
    Vec::new()
}

impl Plugin for Navigator {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        // The call methods come from the settings; a change resets the cache.
        host::subscribe(EventKind::SettingsChanged)?;
        // A file opened in another project root means the user switched
        // projects: the index is persisted then (see `on_file_opened`).
        host::subscribe(EventKind::FileOpened)?;
        // An edited mapper XML must not be served from the parsed cache.
        host::subscribe(EventKind::FilesChanged)?;
        host::subscribe(EventKind::FileSaved)?;
        // The index from the last clean exit, if any (a fresh lookup re-proves
        // each entry by reading the XML, so moved or deleted mappers heal).
        self.load_index();
        Ok(())
    }

    /// The one write of the index. Besides a clean exit (`deactivate`), a
    /// project switch writes too — see [`Navigator::on_file_opened`] — so the
    /// index of a project survives closing or switching away from it without
    /// ending the IDE. Both write the clean-exit marker the next start reads
    /// before trusting the copy; a crash (which runs neither) leaves the
    /// marker as it was, and the next start trusts the copy of the last
    /// write — whose entries are re-proven by reading the XML anyway.
    fn deactivate(&mut self) {
        self.save_index();
        let _ = host::storage::set(CLEAN_KEY, "1");
    }

    fn handle_events(&mut self, events: &[Event], _ctx: &Invocation) {
        for e in events {
            match e {
                Event::Other { kind, .. } if kind == "settings-changed" => {
                    self.call_methods = None;
                    self.call_classes = None;
                    // A settings change may alter which XMLs match: restart any sweep.
                    self.sweep = None;
                }
                Event::FileOpened(path) => self.on_file_opened(path),
                // An edited or deleted mapper XML: its parse is stale, and a
                // deleted one must not be served from the index either.
                Event::FileSaved(path) => self.invalidate(path),
                Event::FilesChanged(batch) => {
                    for path in batch.created.iter().chain(&batch.modified).chain(&batch.removed) {
                        self.invalidate(path);
                    }
                }
                _ => {}
            }
        }
    }

    fn run_command(&mut self, id: &str, _ctx: &Invocation, _arg: Option<&str>) -> Result<Option<String>, Error> {
        Err(Error::NotFound(format!("command {id}")))
    }
}

/// Search Everywhere, category `statements`: the query names a statement by
/// `namespace.id` (`com.acme.UserMapper.findById`), by id alone (every
/// namespace's `findById`), or by namespace alone (its statements, listed).
/// Results jump to the id attribute's position in the mapper XML.
///
/// The host gives the call 2 seconds and cancels it when the query changes, so
/// nothing is scanned from scratch: namespaces resolve through the persisted
/// index (an entry that misses is looked up the ordinary way — file name first,
/// then a namespace search — and cached for the next keystroke), and ids come
/// from the XMLs the index names, which stay parsed in `parsed`. A query part
/// is matched case-insensitively, exact matches before prefixes.
impl SearchProvider for Navigator {
    fn search(&mut self, category: &str, query: &str, limit: u32, ctx: &Invocation) -> Result<SearchPage, Error> {
        if category != "statements" {
            return Ok(SearchPage::default());
        }
        let query = query.trim();
        if query.len() > 1024 || query.is_empty() {
            return Ok(SearchPage::default());
        }
        let Some(project) = ctx.project() else { return Ok(SearchPage::default()) };
        // The host validates the page against `limit`; never exceed it.
        let limit = limit.min(200) as usize;
        let mut items: Vec<SearchItem> = Vec::new();
        // A namespace holds dots itself, so the query is read in two passes:
        // whole first (`ns` — every statement of the namespace), then the
        // classic split (ids never hold dots, so the part after the last dot
        // is the id; `ns.still.Iding` lists nothing until the id closes).
        if let Some(ns) = query.strip_suffix('.').filter(|ns| !ns.is_empty()) {
            self.list_statements(ns, &project, &mut items, limit);
        } else if query.contains('.') && !self.list_statements(query, &project, &mut items, limit) {
            let (ns, id) = match query.rsplit_once('.') {
                Some((ns, id)) if !ns.is_empty() && !id.is_empty() => (ns, id),
                _ => return Ok(SearchPage { items, has_more: false }),
            };
            let lower = id.to_lowercase();
            for (path, xml) in self.mapper_xmls(&project, ns) {
                let mut exact: Vec<&Named> = Vec::new();
                let mut prefix: Vec<&Named> = Vec::new();
                for s in &xml.statements {
                    if s.name.is_empty() {
                        continue;
                    }
                    if s.name == id {
                        exact.push(s);
                    } else if s.name.to_lowercase().starts_with(&lower) {
                        prefix.push(s);
                    }
                }
                for s in exact.into_iter().chain(prefix) {
                    if items.len() >= limit {
                        break;
                    }
                    items.push(SearchItem {
                        id: format!("{ns}.{}", s.name),
                        title: s.name.clone(),
                        description: Some(ns.to_string()),
                        target: SearchTarget::Location(Location { path: path.clone(), range: s.range }),
                    });
                }
            }
        } else if !query.contains('.') {
            // `id` alone — the matching statements of every mapper XML the
            // project holds, walked fresh (`**/*.xml`): the navigation index is
            // only history, so on first use (or for mappers never visited) it
            // would answer nothing or skip namespaces.
            let lower = query.to_lowercase();
            let mut seen: BTreeSet<String> = BTreeSet::new();
            if let Ok(files) = project.find_files("**/*.xml", MAX_MAPPERS) {
                for path in files {
                    if items.len() >= limit {
                        break;
                    }
                    let Some(xml) = Self::read_cached(&mut self.parsed, &project, &path) else { continue };
                    let Some(ns) = xml.namespace.as_ref().map(|n| n.name.clone()).filter(|n| !n.is_empty()) else { continue };
                    seen.insert(ns.clone());
                    self.push_statements(&ns, &path, &xml, &lower, &mut items, limit);
                }
            }
            // Namespaces of other open projects (workspace siblings) answered
            // by the persisted index: their files are outside this root's walk.
            // A namespace may map several files (mapper/ + extend/); each is
            // walked, the namespace only once.
            let root = project.root().unwrap_or_default();
            let indexed: Vec<(String, Vec<String>)> = self
                .xml_index
                .get(&root)
                .into_iter()
                .flat_map(|e| e.iter())
                .filter(|(ns, (_, paths))| {
                    !seen.contains(*ns) && paths.as_ref().is_some_and(|p| p.iter().any(|p| !is_under(p, &root)))
                })
                .map(|(ns, (_, paths))| (ns.clone(), paths.clone().unwrap_or_default()))
                .collect();
            for (ns, paths) in indexed {
                for path in paths {
                    if items.len() >= limit {
                        break;
                    }
                    let Some(xml) = Self::read_cached(&mut self.parsed, &project, &path) else { continue };
                    self.push_statements(&ns, &path, &xml, &lower, &mut items, limit);
                }
                seen.insert(ns);
            }
        }
        let has_more = items.len() >= limit;
        items.truncate(limit);
        Ok(SearchPage { items, has_more })
    }
}

impl Navigator {
    /// Every statement of the namespace `ns`, in file order, appended to
    /// `items` (up to `limit`); whether the namespace resolved at all. A
    /// namespace's several files (`mapper/` + `mapper/extend/`) are all
    /// listed, each file's statements in order.
    fn list_statements(
        &mut self,
        ns: &str,
        project: &Project,
        items: &mut Vec<SearchItem>,
        limit: usize,
    ) -> bool {
        let xmls = self.mapper_xmls(project, ns);
        if xmls.is_empty() {
            return false;
        }
        for (path, xml) in xmls {
            for s in xml.statements.iter().filter(|s| !s.name.is_empty()) {
                if items.len() >= limit {
                    return true;
                }
                items.push(SearchItem {
                    id: format!("{ns}.{}", s.name),
                    title: s.name.clone(),
                    description: Some(ns.to_string()),
                    target: SearchTarget::Location(Location { path: path.clone(), range: s.range }),
                });
            }
        }
        true
    }

    /// The parsed mapper XMLs declaring `namespace`: all the files the index
    /// (or a fresh lookup, cached by `xml_for`) maps it to.
    fn mapper_xmls(&mut self, project: &Project, namespace: &str) -> Vec<(String, MapperXml)> {
        self.xml_for(project, namespace)
    }

    /// The statements of one mapper XML whose id starts with `lower` (the
    /// lower-cased query), appended to `items` up to `limit`. Exact matches
    /// come before prefix matches.
    fn push_statements(
        &mut self,
        ns: &str,
        path: &str,
        xml: &MapperXml,
        lower: &str,
        items: &mut Vec<SearchItem>,
        limit: usize,
    ) {
        let mut exact: Vec<&Named> = Vec::new();
        let mut prefix: Vec<&Named> = Vec::new();
        for s in &xml.statements {
            if s.name.is_empty() {
                continue;
            }
            if s.name.to_lowercase() == lower {
                exact.push(s);
            } else if s.name.to_lowercase().starts_with(lower) {
                prefix.push(s);
            }
        }
        for s in exact.into_iter().chain(prefix) {
            if items.len() >= limit {
                break;
            }
            items.push(SearchItem {
                id: format!("{ns}.{}", s.name),
                title: s.name.clone(),
                description: Some(ns.to_string()),
                target: SearchTarget::Location(Location { path: path.to_owned(), range: s.range }),
            });
        }
    }
}

// Keys published to the host's navigation graph (`documentIndexers`). A key
// is an exact string both sides spell the same way, so no per-file state is
// needed and either side may be indexed first:
//
// - `stmt:{namespace}.{id}` — a statement *and* its mapper method: the XML
//   id attribute and the Java method name are both definitions of it, so the
//   gutter arrow on either jumps to the other;
// - `ns:{namespace}` — the `<mapper namespace>` attribute and the interface
//   declaration are both definitions of it, so either side's arrow opens the
//   other;
// - `rm:{namespace}.{id}` — a result map: `<resultMap id>`, `@Results(id)`;
//   `resultMap=`/`extends`/`@ResultMap` references spell the file's own
//   namespace for a bare id, so same-file and cross-file refs resolve alike;
// - `sql:{namespace}.{id}` — a `<sql>` fragment, referenced by
//   `<include refid>` the same way;
// - `type:{name}` — a Java/Kotlin class declaration, referenced by XML
//   `resultType=`/`parameterType=`/`type=`/`ofType=`/`javaType=`. Each class
//   is defined under both its FQN and its simple name, so a dotted value
//   resolves exactly and a bare one (an alias or an unqualified class) to
//   every same-named class.
//
// Statement calls in ordinary classes (`getSqlSession().selectList("ns.id")`)
// publish the call string's range as a reference and marker of the statement's
// key, so a class full of calls gets its arrows from the graph too — the
// provider path (`call_links`) stays as the fallback while the index builds.
//
// Typed calls (`userMapper.findById(id)`) publish `tstmt:{Simple}.{id}` —
// see [`TYPED_STMT_PREFIX`]. The XML side defines the same key next to the
// full `stmt:` one (a service file cannot know the interface's package; the
// simple name is what both sides agree on), so the method name's arrow comes
// from the graph as well; `call_site_links` stays as the fallback.
register_plugin!(Navigator, providers, indexing, search);

/// A key family may name a namespace or id of any length, but the host drops
/// keys past 1024 bytes; publishing one would reject the whole document's
/// batch, so a too-long name is left to the interactive providers.
const MAX_KEY: usize = 1024;

impl DocumentIndexer for Navigator {
    /// One document, one answer, no file I/O: everything comes from the text
    /// the host hands over (the editor's while it is open), so the call stays
    /// inside its budget however large the project. Cross-file resolution
    /// happens in the host's graph once both sides are indexed — a file whose
    /// counterpart is not indexed yet simply answers nothing until the
    /// counterpart's batch runs.
    fn index(&mut self, doc: &IndexedDocument) -> Edges {
        let mut out = Edges::default();
        let path = doc.path.rsplit(['/', '\\']).next().unwrap_or(&doc.path);
        if path.ends_with(".xml") {
            self.index_xml(doc, &mut out);
        } else if path.ends_with(".java") {
            self.index_java(doc, &mut out);
        } else if path.ends_with(".kt") {
            self.index_kotlin(doc, &mut out);
        }
        out
    }
}

impl Navigator {
    /// The graph edges of a mapper XML: its namespace references the
    /// interface, every statement / resultMap / sql id is a definition, and
    /// `resultMap=`, `extends`, `<include refid>`, the Java type attributes
    /// and nested `select=` name their targets.
    fn index_xml(&mut self, doc: &IndexedDocument, out: &mut Edges) {
        let xml = parse_xml(&doc.text);
        let Some(ns) = xml.namespace.clone() else { return };
        let lines = doc.text.lines().count() as u32;
        // The host validates every range against the document's lines; a range
        // the parse raced past an edit cannot be published.
        let in_doc = |range: Range| range.end.line < lines;
        let fits = |key: &str| key.len() <= MAX_KEY;
        // The namespace attribute: a definition of the namespace key (the
        // interface defines it too, whichever was indexed first) and a marker
        // whose arrow opens the interface.
        let ns_key = format!("ns:{}#", ns.name);
        if fits(&ns_key) && in_doc(ns.range) {
            let a = IndexAnchor { key: ns_key.clone(), range: ns.range };
            out.definitions.push(a.clone());
            out.markers.push(a);
        }
        for s in &xml.statements {
            let key = format!("stmt:{}.{}#", ns.name, s.name);
            if fits(&key) && in_doc(s.range) {
                let a = IndexAnchor { key: key.clone(), range: s.range };
                out.definitions.push(a.clone());
                out.markers.push(a);
            }
            // The typed-call key: the statement's id under the namespace's
            // simple name too, for the `userMapper.findById(id)` call sites a
            // service file publishes (it names the interface by its simple
            // type, so it cannot spell the full key). An empty id defines
            // nothing extra.
            if !s.name.is_empty() {
                let simple = ns.name.rsplit('.').next().unwrap_or(&ns.name);
                let key = format!("{TYPED_STMT_PREFIX}{}.{}#", simple, s.name);
                if fits(&key) && in_doc(s.range) {
                    out.definitions.push(IndexAnchor { key, range: s.range });
                }
            }
        }
        for r in &xml.result_maps {
            let key = format!("rm:{}.{}#", ns.name, r.name);
            if fits(&key) && in_doc(r.range) {
                out.definitions.push(IndexAnchor { key, range: r.range });
            }
        }
        for f in &xml.sql_fragments {
            let key = format!("sql:{}.{}#", ns.name, f.name);
            if fits(&key) && in_doc(f.range) {
                out.definitions.push(IndexAnchor { key, range: f.range });
            }
        }
        // References: a dotted value names another namespace's id, a bare one
        // this file's — spell the file's namespace either way.
        let mut reference = |name: &str, range: Range, family: &str, ns: &str| {
            let key = if name.contains('.') {
                format!("{family}:{name}#")
            } else {
                format!("{family}:{}.{name}#", ns)
            };
            if fits(&key) && in_doc(range) {
                out.references.push(IndexAnchor { key, range });
            }
        };
        for r in &xml.result_map_refs {
            reference(&r.name, r.range, "rm", &ns.name);
        }
        for r in &xml.extends_refs {
            reference(&r.name, r.range, "rm", &ns.name);
        }
        for r in &xml.include_refs {
            reference(&r.name, r.range, "sql", &ns.name);
        }
        // Nested statement calls: `select="…"` names another statement, a
        // dotted value `other.ns.other`, a bare one this namespace's.
        for s in &xml.select_refs {
            reference(&s.name, s.range, "stmt", &ns.name);
        }
        // `resultType=` / `type=` / `ofType=` / `javaType=` name Java classes:
        // a dotted value is the FQN (`type:com.acme.User#`), a bare one the
        // simple name (`type:User#`). The class side defines both spellings,
        // so either resolves — a bare name shared by several classes resolves
        // to all of them, like MyBatis's own alias handling.
        for t in &xml.type_refs {
            let key = format!("type:{}#", t.name);
            if fits(&key) && in_doc(t.range) {
                out.references.push(IndexAnchor { key, range: t.range });
            }
        }
        // `property="…"` names a field/getter of the enclosing tag's type: the
        // property key spells the owner as the XML did (an FQN key exactly,
        // a bare one every same-named class — the `type:` spelling above).
        for (p, owner) in xml.properties.iter().zip(&xml.property_owners) {
            let Some(owner) = owner else { continue };
            let key = format!("prop:{owner}.{}#", p.name);
            if fits(&key) && in_doc(p.range) {
                out.references.push(IndexAnchor { key, range: p.range });
            }
        }
        // OGNL expressions: the first identifier references the parameter
        // type's property, the anchor on the identifier itself (`user.age`
        // links the `user`, not the whole `test` value).
        for (e, owner) in xml.ognl_refs.iter().zip(&xml.ognl_owners) {
            let Some(owner) = owner else { continue };
            let Some((at, seg)) = ognl_root(&e.name) else { continue };
            let col = e.range.start.character + at as u32;
            let range = Range::new(Position::new(e.range.start.line, col), Position::new(e.range.start.line, col + seg.chars().count() as u32));
            let key = format!("prop:{owner}.{seg}#");
            if fits(&key) && in_doc(range) {
                out.references.push(IndexAnchor { key, range });
            }
        }
    }

    /// The graph edges of a Java file: a mapper interface's methods define the
    /// statement keys the XML side also defines (either side may be indexed
    /// first), `@Results` ids define result-map keys, `@ResultMap` references
    /// them, every class of the file defines its `type:` key (so XML
    /// `resultType=`/`type=` references resolve), and statement calls in
    /// ordinary classes reference (and mark) the statement their string names.
    fn index_java(&mut self, doc: &IndexedDocument, out: &mut Edges) {
        // Statement calls by name in ordinary classes. The configured call
        // methods and receiver classes apply as on the interactive path; the
        // resolution itself (which XML, which id) is the graph's job. This runs
        // first: an ordinary class has no interface, so `parse_java` names
        // nothing and the mapper half below returns at once.
        if !doc.text.contains("interface ") && doc.text.contains('"') {
            self.index_call_strings(doc, out);
        }
        // Typed calls (`userMapper.findById(id)`) in ordinary classes: each
        // publishes the statement's `tstmt:{Simple}.{id}` key (the interface's
        // simple name — the file cannot spell the full one; the XML side
        // defines it too). `parse_call_sites` skips the string-call methods,
        // so the two features never claim the same site.
        if !doc.text.contains("interface ") && doc.text.contains('(') {
            self.index_call_sites(doc, out);
        }
        // Every class/interface/enum/record of the file defines its `type:` key
        // under its package (`resultType="com.acme.User"` in any mapper XML
        // resolves here). Cheap: one scan, no file I/O.
        let package = doc
            .text
            .lines()
            .find_map(|l| l.trim().strip_prefix("package ").map(|p| p.trim_end_matches(';').trim().to_owned()));
        let lines = doc.text.lines().count() as u32;
        let in_doc = |range: Range| range.end.line < lines;
        let fits = |key: &str| key.len() <= MAX_KEY;
        for decl in type_declarations(&doc.text) {
            let Some(package) = &package else { continue };
            // Both spellings the XML side may use: the FQN resolves a dotted
            // `resultType`, the simple name a bare one (an alias or an
            // unqualified class of any package — every same-named class
            // defines the key, so the reference resolves to each).
            let fqn = format!("{package}.{}", decl.name);
            for key in [format!("type:{fqn}#"), format!("type:{}#", decl.name)] {
                if fits(&key) && in_doc(decl.range) {
                    out.definitions.push(IndexAnchor { key, range: decl.range });
                }
            }
            // The class's fields and getters define their property keys, so a
            // `property="…"` in a resultMap of this class resolves (the
            // getter's key names its property: `getName` → `name`).
            for member in class_members(&doc.text, &decl.name) {
                let key = format!("prop:{fqn}.{}#", member.name);
                if fits(&key) && in_doc(member.range) {
                    out.definitions.push(IndexAnchor { key, range: member.range });
                }
            }
        }
        let java = parse_java(&doc.text);
        let Some(name) = java.name.clone() else { return };
        // The interface declaration: a definition of the namespace key (the
        // XML's `<mapper namespace>` defines it too) and a marker whose arrow
        // opens the XML — the other definition of the key.
        let ns_key = format!("ns:{name}#");
        if let Some(decl) = &java.decl
            && fits(&ns_key)
            && in_doc(decl.range)
        {
            let a = IndexAnchor { key: ns_key.clone(), range: decl.range };
            out.definitions.push(a.clone());
            out.markers.push(a);
        }
        for (m, _) in &java.methods {
            // A method both defines its key (Go to Definition sees the method
            // itself from a call string) and marks it (the gutter arrow opens
            // the XML statement — the other definition of the key, once the
            // XML is indexed).
            let key = format!("stmt:{}.{}#", name, m.name);
            if fits(&key) && in_doc(m.range) {
                out.definitions.push(IndexAnchor { key: key.clone(), range: m.range });
                out.markers.push(IndexAnchor { key, range: m.range });
            }
        }
        for (_, def) in &java.result_ids {
            let key = format!("rm:{}.{}#", name, def.name);
            if fits(&key) && in_doc(def.range) {
                out.definitions.push(IndexAnchor { key, range: def.range });
            }
        }
        for r in &java.result_refs {
            let value = &r.name.name;
            // `@ResultMap("…")`: a dotted value names `other.ns.Map`, a bare
            // one this interface's own `@Results`/XML result map.
            let key = if value.contains('.') {
                format!("rm:{value}#")
            } else {
                format!("rm:{}.{value}#", name)
            };
            if fits(&key) && in_doc(r.name.range) {
                out.references.push(IndexAnchor { key, range: r.name.range });
            }
        }
    }

    /// The graph edges of a Kotlin file: a mapper interface's declaration and
    /// methods define the namespace and statement keys the XML side also
    /// defines (as `index_java` does; Kotlin annotation SQL / `@Results` are
    /// not parsed), the file's classes define their `type:` keys (so XML
    /// `resultType=`/`type=` references resolve), and statement calls in
    /// ordinary classes reference the statement their string names.
    fn index_kotlin(&mut self, doc: &IndexedDocument, out: &mut Edges) {
        if !doc.text.contains("interface ") && doc.text.contains('"') {
            self.index_call_strings(doc, out);
        }
        // Typed calls, as on the Java side (Kotlin's declarations scan
        // differently — `name: Type` — but the call sites are the same shape).
        if !doc.text.contains("interface ") && doc.text.contains('(') {
            self.index_call_sites(doc, out);
        }
        let package = doc
            .text
            .lines()
            .find_map(|l| l.trim().strip_prefix("package ").map(|p| p.trim_end_matches(';').trim().to_owned()));
        let lines = doc.text.lines().count() as u32;
        let in_doc = |range: Range| range.end.line < lines;
        let fits = |key: &str| key.len() <= MAX_KEY;
        for decl in type_declarations(&doc.text) {
            let Some(package) = &package else { continue };
            // Both spellings the XML side may use: the FQN resolves a dotted
            // `resultType`, the simple name a bare one (an alias or an
            // unqualified class of any package — every same-named class
            // defines the key, so the reference resolves to each).
            let fqn = format!("{package}.{}", decl.name);
            for key in [format!("type:{fqn}#"), format!("type:{}#", decl.name)] {
                if fits(&key) && in_doc(decl.range) {
                    out.definitions.push(IndexAnchor { key, range: decl.range });
                }
            }
        }
        for kotlin in kotlin::parse(&doc.text) {
            let Some(name) = kotlin.name.clone() else { continue };
            let ns_key = format!("ns:{name}#");
            if let Some(decl) = &kotlin.decl
                && fits(&ns_key)
                && in_doc(decl.range)
            {
                let a = IndexAnchor { key: ns_key.clone(), range: decl.range };
                out.definitions.push(a.clone());
                out.markers.push(a);
            }
            for (m, _) in &kotlin.methods {
                let key = format!("stmt:{}.{}#", name, m.name);
                if fits(&key) && in_doc(m.range) {
                    out.definitions.push(IndexAnchor { key: key.clone(), range: m.range });
                    out.markers.push(IndexAnchor { key, range: m.range });
                }
            }
        }
    }

    /// The statement-call strings of an ordinary class (shared by the Java and
    /// Kotlin indexers): each references and marks its statement's key.
    fn index_call_strings(&mut self, doc: &IndexedDocument, out: &mut Edges) {
        let lines = doc.text.lines().count() as u32;
        let (methods, classes) = self.load_call_methods();
        for call in parse_calls(&doc.text, &methods, &classes) {
            let (value, s, e) = call.statement;
            let Some((ns, id)) = value.rsplit_once('.') else { continue };
            if ns.is_empty() || id.is_empty() {
                continue;
            }
            let key = format!("stmt:{ns}.{id}#");
            let range = Range::new(position(&doc.text, s), position(&doc.text, e));
            if key.len() <= MAX_KEY && range.end.line < lines {
                out.references.push(IndexAnchor { key: key.clone(), range });
                out.markers.push(IndexAnchor { key, range });
            }
        }
    }

    /// The typed call sites of an ordinary class (shared by the Java and
    /// Kotlin indexers): each `receiver.method(` whose receiver names a
    /// `UserMapper mapper`-shaped declaration in the same file references the
    /// statement's `tstmt:{Simple}.{id}` key and marks it. The declaration's
    /// type may be dotted (`com.acme.UserMapper`) — its simple name is what
    /// the XML side defined the key under, so the last segment is used; a
    /// `name: Type` Kotlin declaration scans the same from the other side.
    /// No file I/O: like every index answer, the resolution (does the
    /// interface exist, does the statement) is the graph's job.
    fn index_call_sites(&mut self, doc: &IndexedDocument, out: &mut Edges) {
        let lines = doc.text.lines().count() as u32;
        let decls = match doc.path.rsplit(['/', '\\']).next().unwrap_or(&doc.path).rsplit('.').next() {
            Some("kt") => kotlin_declarations(&doc.text),
            _ => java_declarations(&doc.text),
        };
        if decls.is_empty() {
            return;
        }
        for site in parse_call_sites(&doc.text) {
            let Some(declared) = site.receiver.rsplit('.').next() else { continue };
            let Some(d) = visible_declaration(&decls, declared, site.range.start) else { continue };
            let type_name = d.type_name.as_str();
            let simple = type_name.rsplit('.').next().unwrap_or(type_name);
            let key = format!("{TYPED_STMT_PREFIX}{}.{}#", simple, site.name);
            if key.len() <= MAX_KEY && site.range.end.line < lines {
                out.references.push(IndexAnchor { key: key.clone(), range: site.range });
                out.markers.push(IndexAnchor { key, range: site.range });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;
    use openidea_plugin::{TextMatch, TextSearch};

    const JAVA: &str = "package com.acme;\n\nimport org.apache.ibatis.annotations.Param;\n\npublic interface UserMapper {\n    User findById(@Param(\"id\") long id);\n\n    int insert(User user);\n\n    default void helper() {}\n\n    List<User> search(String name, int limit);\n}\n";
    const XML: &str = "<?xml version=\"1.0\"?>\n<mapper namespace=\"com.acme.UserMapper\">\n  <select id=\"findById\" resultType=\"User\">\n    select * from users where id = #{id}\n  </select>\n  <insert id=\"insert\">\n    insert into users values (#{user})\n  </insert>\n  <select id=\"\">\n  </select>\n</mapper>\n";
    const AUDIT_JAVA: &str = "package com.acme;\n\npublic interface AuditMapper {\n    Audit findById(@Param(\"id\") long id);\n}\n";
    const AUDIT_XML: &str = "<?xml version=\"1.0\"?>\n<mapper namespace=\"com.acme.AuditMapper\">\n  <select id=\"findById\" resultType=\"Audit\">\n    select * from audits where id = #{id}\n  </select>\n</mapper>\n";

    #[test]
    fn parses_both_sides() {
        let java = parse_java(JAVA);
        assert_eq!(java.name.as_deref(), Some("com.acme.UserMapper"));
        let names: Vec<_> = java
            .methods
            .iter()
            .map(|(m, p)| (m.name.as_str(), p.iter().map(|x| x.name.clone()).collect::<Vec<_>>()))
            .collect();
        assert_eq!(
            names,
            [
                ("findById", vec!["id".to_owned()]),
                ("insert", vec!["user".into()]),
                ("search", vec!["name".into(), "limit".into()])
            ]
        );
        assert_eq!(java.methods[0].0.range, Range::new(Position::new(5, 9), Position::new(5, 17)));
        let xml = parse_xml(XML);
        assert_eq!(xml.namespace.as_ref().map(|n| n.name.as_str()), Some("com.acme.UserMapper"));
        assert_eq!(xml.statements.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["findById", "insert", ""]);
        assert_eq!(xml.statements[0].range, Range::new(Position::new(2, 14), Position::new(2, 22)));
    }

    const KOTLIN: &str = concat!(
        "package com.acme\n",
        "interface UserMapper : BaseMapper<User> {\n",
        "    @MapperHint(\"😀\") fun findById(@Param(\"id\") userId: Long): User?\n",
        "    fun insert(user: User): Int\n",
        "    fun <T> search(values: Map<String, T>, limit: Int): List<User>\n",
        "    object Other { fun unrelated() {} }\n",
        "}\n",
    );

    fn kotlin_setup() -> MockHost {
        let host = MockHost::install();
        host.add_file("src/main/kotlin/UserMapper.kt", KOTLIN);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", XML);
        host.add_file("pom.xml", "<project/>");
        host
    }

    /// The Kotlin parser reads the interface's methods and their effective
    /// parameter names (`@Param("…")` wins), skipping strings, comments,
    /// generics and nested members; a non-mapper Kotlin file parses to
    /// nothing.
    #[test]
    fn parses_kotlin_interfaces() {
        let mut mappers = kotlin::parse(KOTLIN);
        assert_eq!(mappers.len(), 1);
        let mapper = mappers.pop().unwrap();
        assert_eq!(mapper.name.as_deref(), Some("com.acme.UserMapper"));
        let names: Vec<_> =
            mapper.methods.iter().map(|(m, p)| (m.name.as_str(), p.iter().map(|x| x.name.clone()).collect::<Vec<_>>())).collect();
        assert_eq!(
            names,
            [
                ("findById", vec!["id".to_owned()]),
                ("insert", vec!["user".into()]),
                ("search", vec!["values".into(), "limit".into()])
            ]
        );
        // The method name's position covers the name (line 2, after `fun `;
        // positions count chars, so the emoji inside the annotation is one).
        assert_eq!(mapper.methods[0].0.range, Range::new(Position::new(2, 26), Position::new(2, 34)));
        // `fun unrelated()` inside the nested `object` is not a member.
        assert!(kotlin::parse("class Service {\n    fun unrelated() {}\n}\n").is_empty());
    }

    /// A Kotlin mapper interface and its XML link both ways: the interface's
    /// methods get arrows to the statements, the XML's namespace and ids jump
    /// back to the Kotlin declaration and methods, and `#{…}` completion in
    /// the XML sees the Kotlin parameters.
    #[test]
    fn navigates_between_kotlin_and_xml() {
        let _host = kotlin_setup();        let kotlin = doc("/project/src/main/kotlin/UserMapper.kt", "kotlin", KOTLIN);
        let xml = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", XML);
        let mut n = Navigator::default();
        let marker_lines = |markers: Vec<LineMarker>| markers.iter().map(|m| m.line).collect::<Vec<_>>();
        assert_eq!(marker_lines(n.line_markers(&kotlin)), [2, 3]);
        assert_eq!(marker_lines(n.line_markers(&xml)), [1, 2, 5]);

        // `findById` in Kotlin → the `<select id="findById">` in XML.
        let from_kotlin = n.definition(&kotlin, Position::new(2, 28));
        assert_eq!(from_kotlin[0].path, xml.path);
        assert_eq!(from_kotlin[0].range.start, Position::new(2, 14));

        // The XML namespace → the Kotlin interface declaration; the statement
        // id → the Kotlin method.
        let namespace = n.definition(&xml, Position::new(1, 25));
        assert_eq!(namespace[0].path, kotlin.path);
        assert_eq!(namespace[0].range.start, Position::new(1, 10));
        let statement = n.definition(&xml, Position::new(2, 16));
        assert_eq!(statement[0].path, kotlin.path);
        assert_eq!(statement[0].range.start, Position::new(2, 26));

        // The XML's `#{` completion offers the Kotlin parameter names.
        let text = XML.replace("#{id}", "#{");
        let xml = doc(&xml.path, "xml", &text);
        let params = n.completion(&xml, Position::new(3, 38), None);
        assert_eq!(params.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["id"]);
    }

    /// A Kotlin mapper in a file named unlike the interface (and outside a
    /// package-named directory) is still found from the XML side — through
    /// the project search, cached per root.
    #[test]
    fn finds_kotlin_mapper_in_a_differently_named_file() {
        let host = MockHost::install();
        let path = "src/main/kotlin/Mappers.kt";
        host.add_file(path, "package com.acme\n/* /* nested */ interface Fake */\ninterface Empty\ninterface UserMapper { fun findById(): User }\n");
        // The mock keeps only the last handler, so this one answers both the
        // XML namespace lookups (via `add_mapper`'s shape below) and the
        // Kotlin interface search. Register it last, dispatch on the query.
        add_mapper(&host, "UserMapper.xml", XML);
        host.add_file("pom.xml", "<project/>");
        let xml_file = format!("/project/{path}");
        host.on_search(move |query, _| {
            if query.include == ["**/*.xml"] {
                let namespace = query.pattern.split(r#"["']"#).nth(1).unwrap_or_default();
                let line = XML.lines().position(|l| l.contains(&format!("namespace=\"{namespace}\"")));
                let matches = line
                    .map(|line| TextMatch {
                        location: Location {
                            path: "/project/UserMapper.xml".into(),
                            range: Range::new(Position::new(line as u32, 0), Position::new(line as u32, 0)),
                        },
                        line: String::new(),
                    })
                    .into_iter()
                    .collect();
                return Ok(TextSearch { matches, limit_hit: false });
            }
            assert_eq!(query.include, ["**/*.kt"]);
            assert!(query.pattern.contains("UserMapper"), "{query:?}");
            Ok(TextSearch {
                matches: vec![TextMatch {
                    location: Location {
                        path: xml_file.clone(),
                        range: Range::new(Position::new(3, 0), Position::new(3, 0)),
                    },
                    line: String::new(),
                }],
                limit_hit: false,
            })
        });
        let mut n = Navigator::default();
        let xml = doc("/project/UserMapper.xml", "xml", XML);
        let namespace = n.definition(&xml, Position::new(1, 25));
        assert_eq!(namespace[0].path, format!("/project/{path}"));
        assert_eq!(namespace[0].range.start, Position::new(3, 10));
        let statement = n.definition(&xml, Position::new(2, 16));
        assert_eq!(statement[0].range.start, Position::new(3, 27));
    }

    /// The background index publishes the Kotlin interface's namespace and
    /// statement keys like the Java side's, so the arrows come from the
    /// host's graph without an editor call.
    #[test]
    fn indexes_kotlin_interfaces() {
        let _host = MockHost::install();
        let mut n = Navigator::default();
        let edges = n.index(&indexed("src/main/kotlin/UserMapper.kt", KOTLIN));
        let (defs, refs, markers) = keys(&edges);
        assert_eq!(defs, ["ns:com.acme.UserMapper#", "stmt:com.acme.UserMapper.findById#", "stmt:com.acme.UserMapper.insert#", "stmt:com.acme.UserMapper.search#", "type:Other#", "type:UserMapper#", "type:com.acme.Other#", "type:com.acme.UserMapper#"]);
        assert!(refs.is_empty());
        assert_eq!(markers, ["ns:com.acme.UserMapper#", "stmt:com.acme.UserMapper.findById#", "stmt:com.acme.UserMapper.insert#", "stmt:com.acme.UserMapper.search#"]);
        // Statement calls by name in a Kotlin class index like the Java side's.
        let calls = "class UserService {\n    fun get(id: Long) {\n        session.selectList(\"com.acme.UserMapper.findById\", id)\n    }\n}\n";
        let edges = n.index(&indexed("src/main/kotlin/UserService.kt", calls));
        let (defs, refs, markers) = keys(&edges);
        assert_eq!(defs, Vec::<String>::new());
        assert_eq!(refs, ["stmt:com.acme.UserMapper.findById#"]);
        assert_eq!(markers, ["stmt:com.acme.UserMapper.findById#"]);
    }

    const ANNOTATED: &str = concat!(
        "package com.acme;\n\n",
        "import org.apache.ibatis.annotations.Param;\n\n",
        "public interface UserMapper {\n",
        "    @Select(\"SELECT (a, b) FROM users WHERE c = ')' OR d = 'x, y'\")\n",
        "    List<User> selectAnnotated(Long id);\n\n",
        "    @Cacheable(key = @Key(value = \"x(y)\", of = {@Part(\"a)b\"), @Part(\"c,d\")}))\n",
        "    @Override\n",
        "    // a comment (with parens) before the name\n",
        "    User findAnnotated(@Param(\"id\") Long id, @Size(min = 1, max = 5) String name);\n\n",
        "    List<User> selectPlain(Long id);\n",
        "}\n"
    );

    const ANNOTATED_XML: &str = "<?xml version=\"1.0\"?>\n<mapper namespace=\"com.acme.UserMapper\">\n  <select id=\"selectAnnotated\" resultType=\"User\">SELECT (a, b) FROM users</select>\n  <select id=\"findAnnotated\">SELECT 1</select>\n</mapper>\n";

    /// An indexed document (the indexer's `Document`, keyed by path only).
    fn indexed(path: &str, text: &str) -> IndexedDocument {
        IndexedDocument { path: path.into(), text: text.into(), symbols: Vec::new() }
    }

    fn keys(edges: &Edges) -> (Vec<String>, Vec<String>, Vec<String>) {
        fn sorted(anchors: &[IndexAnchor]) -> Vec<String> {
            let mut keys: Vec<String> = anchors.iter().map(|a| a.key.clone()).collect();
            keys.sort();
            keys.dedup();
            keys
        }
        (sorted(&edges.definitions), sorted(&edges.references), sorted(&edges.markers))
    }

    /// The XML side of the index: definitions of `stmt:`/`rm:`/`sql:`/`ns:`
    /// keys with markers on the namespace and statements.
    #[test]
    fn indexes_xml_definitions_and_markers() {
        let mut n = Navigator::default();
        let edges = n.index(&indexed("/project/src/main/resources/mapper/UserMapper.xml", XML));
        let (defs, refs, markers) = keys(&edges);
        assert_eq!(
            defs,
            [
                "ns:com.acme.UserMapper#",
                "stmt:com.acme.UserMapper.#",   // the empty id: still published
                "stmt:com.acme.UserMapper.findById#",
                "stmt:com.acme.UserMapper.insert#",
                "tstmt:UserMapper.findById#",   // the typed-call alias (simple name)
                "tstmt:UserMapper.insert#",
            ]
        );
        assert_eq!(refs, ["type:User#"], "the bare `resultType` is published under its simple name");
        assert_eq!(markers, ["ns:com.acme.UserMapper#", "stmt:com.acme.UserMapper.#", "stmt:com.acme.UserMapper.findById#", "stmt:com.acme.UserMapper.insert#"]);
        // The `findById` definition sits on the id value's range (line 2, UTF-16).
        let def = edges.definitions.iter().find(|a| a.key == "stmt:com.acme.UserMapper.findById#").unwrap();
        assert_eq!(def.range.start, Position::new(2, 14));
    }

    /// A richer XML: resultMaps, sql fragments and their references resolve to
    /// the same fully qualified keys on both sides.
    #[test]
    fn indexes_xml_references() {
        const MAPPER: &str = concat!(
            "<mapper namespace=\"com.acme.UserMapper\">\n",           // 0
            "  <sql id=\"cols\">id, name</sql>\n",                    // 1
            "  <resultMap id=\"base\" extends=\"other.ns.Parent\">\n", // 2
            "    <include refid=\"cols\"/>\n",                        // 3
            "  </resultMap>\n",                                       // 4
            "  <select id=\"find\" resultMap=\"base\">select <include refid=\"com.acme.UserMapper.cols\"/> from users</select>\n", // 5
            "</mapper>\n",                                            // 6
        );
        let mut n = Navigator::default();
        let edges = n.index(&indexed("/project/m/UserMapper.xml", MAPPER));
        let (defs, refs, _) = keys(&edges);
        assert_eq!(
            defs,
            [
                "ns:com.acme.UserMapper#",
                "rm:com.acme.UserMapper.base#",
                "sql:com.acme.UserMapper.cols#",
                "stmt:com.acme.UserMapper.find#",
                "tstmt:UserMapper.find#",
            ]
        );
        // `extends="other.ns.Parent"` is dotted (another namespace), the bare
        // `resultMap="base"` and `refid="cols"` resolve within this namespace;
        // the dotted `refid` too, spelled in full.
        assert_eq!(
            refs,
            [
                "rm:com.acme.UserMapper.base#",
                "rm:other.ns.Parent#",
                "sql:com.acme.UserMapper.cols#",
            ]
        );
    }

    /// The Java side of the index: interface methods define `stmt:` keys (the
    /// XML side defines the same ones), `@Results` ids define `rm:` keys,
    /// `@ResultMap` references them, and statement calls in ordinary classes
    /// reference the statement keys.
    #[test]
    fn indexes_java_definitions_refs_and_calls() {
        let mut n = Navigator::default();
        let edges = n.index(&indexed("/project/src/main/java/com/acme/UserMapper.java", JAVA));
        let (defs, refs, markers) = keys(&edges);
        assert_eq!(
            defs,
            [
                "ns:com.acme.UserMapper#",
                "stmt:com.acme.UserMapper.findById#",
                "stmt:com.acme.UserMapper.insert#",
                "stmt:com.acme.UserMapper.search#",
                "type:UserMapper#",
                "type:com.acme.UserMapper#",
            ]
        );
        assert_eq!(refs, Vec::<String>::new(), "the namespace key is defined on both sides, never referenced");
        assert_eq!(markers, ["ns:com.acme.UserMapper#", "stmt:com.acme.UserMapper.findById#", "stmt:com.acme.UserMapper.insert#", "stmt:com.acme.UserMapper.search#"]);
        // The `findById` definition sits on the method name (line 5).
        let def = edges.definitions.iter().find(|a| a.key == "stmt:com.acme.UserMapper.findById#").unwrap();
        assert_eq!(def.range.start, Position::new(5, 9));

        let _host = service_setup();
        let mut n = Navigator::default();
        let edges = n.index(&indexed("/project/src/main/java/com/acme/UserService.java", SERVICE));
        let (defs, refs, markers) = keys(&edges);
        // No mapper keys, but the class itself is a definition (both the FQN
        // and the simple name, like any type): XML `type=` references resolve.
        assert_eq!(defs, ["type:UserService#", "type:com.acme.UserService#"]);
        // `missingMapper.gone` and `com.acme.UserMapper.nostmt` are still
        // published: the graph decides whether their statements exist.
        assert_eq!(refs, ["stmt:com.acme.UserMapper.findById#", "stmt:com.acme.UserMapper.insert#", "stmt:com.acme.UserMapper.nostmt#", "stmt:missingMapper.gone#"]);
        assert_eq!(refs, markers, "call sites are markers too");
        // The first call's range covers the string value on its line.
        let first = edges.references.iter().find(|a| a.key == "stmt:com.acme.UserMapper.findById#").unwrap();
        assert_eq!(first.range.start, Position::new(4, 43));
    }

    /// A mapper XML, found by the namespace search like the host's Find in Files would.
    fn add_mapper(host: &MockHost, path: &'static str, text: &'static str) {
        host.add_file(path, text);
        host.on_search(move |query, _| {
            assert!(query.regex && query.include == ["**/*.xml"], "{query:?}");
            let namespace = query.pattern.split(r#"["']"#).nth(1).unwrap_or_default().replace('\\', "");
            let line = text.lines().position(|l| l.contains(&format!("namespace=\"{namespace}\"")));
            let matches = line
                .map(|line| TextMatch {
                    location: Location {
                        path: format!("/project/{path}"),
                        range: Range::new(Position::new(line as u32, 0), Position::new(line as u32, 0)),
                    },
                    line: String::new(),
                })
                .into_iter()
                .collect();
            Ok(TextSearch { matches, limit_hit: false })
        });
    }

    fn setup() -> MockHost {
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserMapper.java", JAVA);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", XML);
        host.add_file("pom.xml", "<project/>");
        host
    }

    fn annotated_setup() -> MockHost {
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserMapper.java", ANNOTATED);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", ANNOTATED_XML);
        host.add_file("pom.xml", "<project/>");
        host
    }

    /// Methods behind method-level annotations keep their names, parameters and
    /// positions: the scanner skips comments, strings and annotation arguments
    /// (nested annotations, `(` `)` `{` `}` `,` in strings) before the name.
    #[test]
    fn parses_methods_with_annotations() {
        let java = parse_java(ANNOTATED);
        let names: Vec<_> = java
            .methods
            .iter()
            .map(|(m, p)| (m.name.as_str(), p.iter().map(|x| x.name.clone()).collect::<Vec<_>>()))
            .collect();
        assert_eq!(
            names,
            [
                ("selectAnnotated", vec!["id".to_owned()]),
                ("findAnnotated", vec!["id".to_owned(), "name".to_owned()],),
                ("selectPlain", vec!["id".to_owned()])
            ],
            "annotation names must not become method names, @Param wins, argument commas must not split a parameter"
        );
        // `    List<User> ` before the name on its line (UTF-16 columns).
        assert_eq!(java.methods[0].0.range, Range::new(Position::new(6, 15), Position::new(6, 30)));
        assert_eq!(java.methods[1].0.range, Range::new(Position::new(11, 9), Position::new(11, 22)));
    }

    /// A multibyte annotation string on the name's line keeps UTF-16 columns:
    /// `中文` is one unit each and `😀` two, while bytes would run ahead.
    #[test]
    fn keeps_utf16_columns_around_multibyte_annotations() {
        let text = "package com.acme;\n\npublic interface UserMapper {\n    @Select(\"中文 😀 注释\") List<User> find(Long id);\n}\n";
        let java = parse_java(text);
        assert_eq!(java.methods.len(), 1);
        assert_eq!(java.methods[0].0.name, "find");
        // `"中文 😀 注释"` costs 10 UTF-16 units (😀 two); `find` starts at 4 + 8 + 1 + 10 + 1 + 11 = 35.
        assert_eq!(java.methods[0].0.range, Range::new(Position::new(3, 35), Position::new(3, 39)));
        assert_eq!(java.methods[0].1.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["id"]);
    }

    /// Annotated methods still get both directions of navigation.
    #[test]
    fn navigates_annotated_methods() {
        let _host = annotated_setup();
        let mut n = Navigator::default();
        let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", ANNOTATED);
        let markers = n.line_markers(&java);
        assert_eq!(markers.iter().map(|m| m.line).collect::<Vec<_>>(), [6, 11], "selectPlain has no statement");
        assert_eq!(markers[1].tooltip, "Go to UserMapper.xml: findAnnotated");

        let xml = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", ANNOTATED_XML);
        let to_java = n.definition(&xml, Position::new(2, 20));
        assert_eq!(to_java.len(), 1);
        assert_eq!(
            (to_java[0].path.ends_with("UserMapper.java"), to_java[0].range.start),
            (true, Position::new(6, 15)),
            "the XML statement jumps back to the annotated method"
        );
    }

    fn doc(path: &str, language: &str, text: &str) -> Document {
        Document { path: path.into(), language: language.into(), version: 1, text: text.into() }
    }

    #[test]
    fn navigates_both_ways() {
        let _host = setup();
        let mut n = Navigator::default();
        let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", JAVA);
        let markers = n.line_markers(&java);
        assert_eq!(markers.iter().map(|m| m.line).collect::<Vec<_>>(), [5, 7], "search has no statement");
        assert_eq!(markers[0].tooltip, "Go to UserMapper.xml: findById");
        let target = markers[0].target.as_ref().unwrap();
        assert_eq!(
            (target.path.as_str(), target.range.start),
            ("/project/src/main/resources/mapper/UserMapper.xml", Position::new(2, 14))
        );

        let xml = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", XML);
        let to_java = n.definition(&xml, Position::new(5, 15));
        assert_eq!(to_java.len(), 1);
        assert_eq!((to_java[0].path.ends_with("UserMapper.java"), to_java[0].range.start), (true, Position::new(7, 8)));
        assert!(n.definition(&xml, Position::new(3, 5)).is_empty(), "not on an id");
        let markers = n.line_markers(&xml);
        assert_eq!(markers[0].tooltip, "Go to interface UserMapper");
        assert_eq!(markers[1].tooltip, "Go to UserMapper.findById()");
    }

    /// The XML named like the interface is found by its file name, which the
    /// project index answers: no text search through the project's XML files.
    #[test]
    fn finds_the_xml_named_like_the_interface_without_searching() {
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserMapper.java", JAVA);
        host.add_file("src/main/resources/mapper/UserMapper.xml", XML);
        // The same file name mapping another interface is passed over.
        host.add_file("other/mapper/UserMapper.xml", "<mapper namespace=\"com.other.UserMapper\">\n</mapper>\n");
        host.on_search(|query, _| panic!("searched: {query:?}"));
        let mut n = Navigator::default();
        let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", JAVA);
        let markers = n.line_markers(&java);
        assert_eq!(markers.iter().map(|m| m.line).collect::<Vec<_>>(), [5, 7]);
        assert_eq!(markers[0].target.as_ref().unwrap().path, "/project/src/main/resources/mapper/UserMapper.xml");
    }

    /// An XML named otherwise is found by its namespace, once: the path is kept.
    #[test]
    fn searches_for_an_xml_named_differently_and_keeps_it() {
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserMapper.java", JAVA);
        host.add_file("src/main/resources/sql/users.xml", XML);
        let searches = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = searches.clone();
        host.on_search(move |_, _| {
            count.set(count.get() + 1);
            let location = Location {
                path: "/project/src/main/resources/sql/users.xml".into(),
                range: Range::new(Position::new(1, 0), Position::new(1, 0)),
            };
            Ok(TextSearch { matches: vec![TextMatch { location, line: String::new() }], limit_hit: false })
        });
        let mut n = Navigator::default();
        let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", JAVA);
        for _ in 0..2 {
            let markers = n.line_markers(&java);
            assert_eq!(markers[0].tooltip, "Go to users.xml: findById");
        }
        assert_eq!(searches.get(), 1);
    }

    #[test]
    fn method_annotations_do_not_swallow_the_method_name() {
        // A method-level annotation with arguments: `stmt.find('(')` would land
        // inside `@DataPermission(…)` and read `DataPermission` as the name.
        let java = parse_java(
            "package com.acme;\n\npublic interface SecuredMapper {\n    @DataPermission(column = \"id\", scope = (@Scope(\"self\")))\n    List<User> findAll(@Param(\"org\") String org);\n\n    @org.acme.Check(value = \"(nested)\")\n    int count();\n}\n",
        );
        let names: Vec<_> = java
            .methods
            .iter()
            .map(|(m, p)| (m.name.as_str(), p.iter().map(|x| x.name.clone()).collect::<Vec<_>>()))
            .collect();
        assert_eq!(names, [("findAll", vec!["org".to_owned()]), ("count", Vec::<String>::new())]);
    }

    const REFS_XML: &str = concat!(
        "<?xml version=\"1.0\"?>\n",
        "<mapper namespace=\"com.acme.OrderMapper\">\n",
        "  <resultMap id=\"orderMap\" type=\"Order\">\n",
        "    <association property=\"user\" resultMap=\"userMap\"/>\n",
        "  </resultMap>\n",
        "  <resultMap id=\"fullMap\" extends=\"orderMap\"/>\n",
        "  <sql id=\"baseColumns\">id, total</sql>\n",
        "  <select id=\"find\" resultMap=\"com.acme.OrderMapper.fullMap\">\n",
        "    select <include refid=\"baseColumns\"/> from orders\n",
        "  </select>\n",
        "</mapper>\n"
    );

    #[test]
    fn parses_result_maps_sql_and_refs() {
        let xml = parse_xml(REFS_XML);
        assert_eq!(xml.namespace.as_ref().map(|n| n.name.as_str()), Some("com.acme.OrderMapper"));
        fn names(v: &[Named]) -> Vec<&str> {
            v.iter().map(|n| n.name.as_str()).collect()
        }
        assert_eq!(names(&xml.result_maps), ["orderMap", "fullMap"]);
        assert_eq!(names(&xml.sql_fragments), ["baseColumns"]);
        assert_eq!(names(&xml.result_map_refs), ["userMap", "com.acme.OrderMapper.fullMap"]);
        assert_eq!(names(&xml.extends_refs), ["orderMap"]);
        assert_eq!(names(&xml.include_refs), ["baseColumns"]);
        // `resultMap="userMap"` value on line 3 (0-based).
        assert_eq!(xml.result_map_refs[0].range, Range::new(Position::new(3, 44), Position::new(3, 51)));
        let java = parse_java("package com.acme;\npublic interface OrderMapper {\n}\n");
        assert_eq!(java.name.as_deref(), Some("com.acme.OrderMapper"));
        assert_eq!(
            java.decl.map(|d| (d.name, d.range)),
            Some(("OrderMapper".to_owned(), Range::new(Position::new(1, 17), Position::new(1, 28))))
        );
    }

    #[test]
    fn navigates_namespace_result_maps_and_includes() {
        let host = MockHost::install();
        host.add_file(
            "src/main/java/com/acme/OrderMapper.java",
            "package com.acme;\npublic interface OrderMapper {\n}\n",
        );
        add_mapper(&host, "src/main/resources/mapper/OrderMapper.xml", REFS_XML);
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();
        let xml = doc("/project/src/main/resources/mapper/OrderMapper.xml", "xml", REFS_XML);

        // `<mapper namespace>` → the interface; unresolvable refs link nowhere.
        let to_iface = n.definition(&xml, Position::new(1, 25));
        assert_eq!(to_iface.len(), 1);
        assert_eq!(
            (to_iface[0].path.ends_with("OrderMapper.java"), to_iface[0].range.start),
            (true, Position::new(1, 17))
        );
        assert!(n.definition(&xml, Position::new(3, 40)).is_empty(), "userMap lives in no indexed file");

        // `extends="orderMap"` → the parent resultMap; `refid` → the `<sql>` id.
        let to_parent = n.definition(&xml, Position::new(5, 37));
        assert_eq!(to_parent.len(), 1);
        assert_eq!(to_parent[0].range.start, Position::new(2, 17));
        let to_sql = n.definition(&xml, Position::new(8, 30));
        assert_eq!(to_sql.len(), 1);
        assert_eq!(to_sql[0].range.start, Position::new(6, 11));

        // `namespace.id` form resolves within the same file.
        let to_full = n.definition(&xml, Position::new(7, 45));
        assert_eq!(to_full.len(), 1);
        assert_eq!(to_full[0].range.start, Position::new(5, 17));

        // `<include refid="` completes this file's `<sql>` ids.
        let items = n.completion(&xml, Position::new(8, 29), None);
        assert_eq!(items.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["baseColumns"]);
    }

    #[test]
    fn completes_ids_and_parameters() {
        let _host = setup();
        let mut n = Navigator::default();
        let xml = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", XML);
        let ids = n.completion(&xml, Position::new(8, 14), None);
        assert_eq!(ids.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["search"], "unmapped methods only");
        let text = XML.replace("#{id}", "#{");
        let xml = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", &text);
        let params = n.completion(&xml, Position::new(3, 38), None);
        assert_eq!(params.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["id"]);
    }

    const ANNOTATED_SQL: &str = concat!(
        "package com.acme;\n",
        "import org.apache.ibatis.annotations.Param;\n",
        "import org.apache.ibatis.annotations.Select;\n",
        "public interface UserMapper {\n",
        "    @Select(\"SELECT * FROM users WHERE id = #{id} AND name = #{name}\")\n",
        "    User find(@Param(\"id\") Long id, String name);\n",
        "}\n"
    );

    fn annotation_setup() -> MockHost {
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserMapper.java", ANNOTATED_SQL);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", ANNOTATED_XML);
        host.add_file("pom.xml", "<project/>");
        host
    }

    /// `#{…}` inside an annotation's SQL jumps to the `@Param`/parameter, with
    /// no XML statement involved (pure-annotation mappers work too).
    #[test]
    fn navigates_annotation_sql_params_to_params() {
        let _host = annotation_setup();
        let java = parse_java(ANNOTATED_SQL);
        assert_eq!(java.annotation_sql.len(), 1);
        assert_eq!(java.annotation_sql[0].params.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["id", "name"]);
        let doc = doc("/project/src/main/java/com/acme/UserMapper.java", "java", ANNOTATED_SQL);
        let mut n = Navigator::default();
        let line = ANNOTATED_SQL.lines().nth(4).unwrap();
        let col = line.find("#{id}").unwrap() + 3;
        let got = n.definition(&doc, Position::new(4, col as u32));
        let want = java.methods[0].1.iter().find(|p| p.name == "id").unwrap().range;
        assert_eq!(got, vec![Location { path: doc.path.clone(), range: want }]);
        // The second parameter resolves too.
        let col = line.find("#{name}").unwrap() + 3;
        let got = n.definition(&doc, Position::new(4, col as u32));
        let want = java.methods[0].1.iter().find(|p| p.name == "name").unwrap().range;
        assert_eq!(got, vec![Location { path: doc.path.clone(), range: want }]);
    }

    /// After `#{` inside an annotation's SQL string: the method's parameters.
    #[test]
    fn completes_annotation_sql_params() {
        let _host = annotation_setup();
        let mut n = Navigator::default();
        let text = ANNOTATED_SQL.replacen("#{id}", "#{", 1);
        let doc = doc("/project/src/main/java/com/acme/UserMapper.java", "java", &text);
        let line = text.lines().nth(4).unwrap();
        let col = line.find("#{").unwrap() + 2;
        let items = n.completion(&doc, Position::new(4, col as u32), None);
        assert_eq!(items.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["id", "name"]);
        // Outside a SQL string there is nothing to complete.
        let plain = n.completion(&doc, Position::new(5, 10), None);
        assert!(plain.is_empty());
    }

    const RESULT_JAVA: &str = concat!(
        "package com.acme;\n",
        "import org.apache.ibatis.annotations.Result;\n",
        "import org.apache.ibatis.annotations.ResultMap;\n",
        "import org.apache.ibatis.annotations.Results;\n",
        "import org.apache.ibatis.annotations.Select;\n",
        "public interface UserMapper {\n",
        "    @Select(\"SELECT * FROM users WHERE id = #{id}\")\n",
        "    @ResultMap(\"userMap\")\n",
        "    User findById(Long id);\n",
        "\n",
        "    @Results(\n",
        "        id = \"orderMap\",\n",
        "        value = {@Result(property = \"userName\", column = \"user_name\")}\n",
        "    )\n",
        "    @ResultMap(\"orderMap\")\n",
        "    Order findOrder(Long id);\n",
        "}\n"
    );

    const RESULT_XML: &str = concat!(
        "<?xml version=\"1.0\"?>\n",
        "<mapper namespace=\"com.acme.UserMapper\">\n",
        "  <resultMap id=\"userMap\" type=\"User\">\n",
        "    <id property=\"id\" column=\"user_id\"/>\n",
        "  </resultMap>\n",
        "  <resultMap id=\"extraMap\" type=\"User\"/>\n",
        "  <select id=\"findById\" resultMap=\"userMap\">\n",
        "    select * from users where id = #{id}\n",
        "  </select>\n",
        "</mapper>\n"
    );

    /// `type=`/`ofType=`/`resultType=` name Java classes; `select=` on a
    /// nested `<association>` names another statement; `property=` values are
    /// captured with the owner type the enclosing tag named — re-owned when a
    /// nested `<collection ofType>` redefines it.
    #[test]
    fn parses_types_properties_and_select_refs() {
        const TYPES_XML: &str = concat!(
            "<?xml version=\"1.0\"?>\n",                                              // 0
            "<mapper namespace=\"com.acme.OrderMapper\">\n",                          // 1
            "  <select id=\"find\" parameterType=\"com.acme.Query\">SELECT 1</select>\n", // 2
            "  <resultMap id=\"orderMap\" type=\"Order\">\n",                         // 3
            "    <id property=\"id\" column=\"order_id\"/>\n",                        // 4
            "    <result property=\"total\" column=\"total\"/>\n",                    // 5
            "    <collection property=\"items\" ofType=\"OrderItem\">\n",             // 6
            "      <result property=\"qty\" column=\"qty\"/>\n",                      // 7
            "      <association property=\"buyer\" javaType=\"Buyer\" select=\"findUser\"/>\n", // 8
            "    </collection>\n",                                                    // 9
            "  </resultMap>\n",                                                       // 10
            "</mapper>\n",                                                            // 11
        );
        let xml = parse_xml(TYPES_XML);
        assert_eq!(
            xml.type_refs.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            ["com.acme.Query", "Order", "OrderItem", "Buyer"]
        );
        assert_eq!(
            xml.properties.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["id", "total", "items", "qty", "buyer"]
        );
        // The owner is the last type named before the property: the
        // resultMap's `Order` for its direct children (the collection's own
        // `items` too), the collection's `OrderItem` inside it (the
        // association's `buyer` too), and the association's `Buyer` for its
        // own children.
        assert_eq!(
            xml.property_owners.iter().map(|o| o.as_deref()).collect::<Vec<_>>(),
            [Some("Order"), Some("Order"), Some("Order"), Some("OrderItem"), Some("OrderItem")]
        );
        assert_eq!(xml.select_refs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["findUser"]);
        // The `ofType` value's range covers the value (line 6, after
        // `<collection property="items" `).
        let of_type = &xml.type_refs[2];
        assert_eq!(of_type.range, Range::new(Position::new(6, 41), Position::new(6, 50)));
    }

    /// `resultType="…"` in XML jumps to the class's declaration: an FQN is
    /// found at its package path, a bare name by searching the project (an
    /// unrelated same-named file that does not declare the class is skipped).
    #[test]
    fn navigates_xml_types_to_their_classes() {
        let host = MockHost::install();
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", XML);
        host.add_file("src/main/java/com/acme/User.java", "package com.acme;\n\npublic class User {\n    private long id;\n}\n");
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();
        let xml = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", XML);
        // The bare `resultType="User"` on line 2: the value starts at col 39.
        let line = XML.lines().nth(2).unwrap();
        let col = line.find("\"User\"").unwrap() + 1;
        let got = n.definition(&xml, Position::new(2, col as u32));
        assert_eq!(got.len(), 1);
        assert!(got[0].path.ends_with("User.java"), "{}", got[0].path);
        assert_eq!(got[0].range, Range::new(Position::new(2, 13), Position::new(2, 17)));

        // An FQN resolves without a search: the same class spelled in full.
        let fqn_xml = XML.replace("resultType=\"User\"", "resultType=\"com.acme.User\"");
        let xml = doc(&xml.path, "xml", &fqn_xml);
        let line = fqn_xml.lines().nth(2).unwrap();
        let col = line.find("\"com.acme").unwrap() + 1;
        let got = n.definition(&xml, Position::new(2, col as u32));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].range, Range::new(Position::new(2, 13), Position::new(2, 17)));

        // A same-named file that declares another type proves nothing: the
        // next candidate wins, and none resolve when no candidate declares it.
        let host2 = MockHost::install();
        host2.add_file("src/main/java/other/User.java", "package other;\nclass Unrelated {\n}\n");
        add_mapper(&host2, "src/main/resources/mapper/UserMapper.xml", XML);
        host2.add_file("pom.xml", "<project/>");
        let xml = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", XML);
        assert!(Navigator::default().definition(&xml, Position::new(2, 40)).is_empty());
    }

    /// A JDK type (`java.util.HashMap`) has no declaration in the project: it
    /// links nowhere — and never spends a bare-name lookup, so a `HashMap`
    /// project class after it still resolves under the same budget.
    #[test]
    fn jdk_types_skip_the_lookup_and_keep_the_budget() {
        const JDK_XML: &str = concat!(
            "<?xml version=\"1.0\"?>\n",                                        // 0
            "<mapper namespace=\"fingerprint\">\n",                             // 1
            "  <select id=\"all\" parameterType=\"java.util.HashMap\">SELECT 1</select>\n", // 2
            "  <select id=\"one\" parameterType=\"HashMap\">SELECT 1</select>\n", // 3
            "</mapper>\n",                                                      // 4
        );
        let host = MockHost::install();
        // A project class named `HashMap` exists (so the bare-name search has
        // a candidate) and a `java/util` directory does not.
        host.add_file("src/main/java/vo/HashMap.java", "package vo;\n\npublic class HashMap {\n}\n");
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();
        let xml = doc("/project/src/main/resources/mapper/fingerprint.xml", "xml", JDK_XML);

        // The JDK FQN on line 2: no link.
        let line2 = JDK_XML.lines().nth(2).unwrap();
        let fqn_col = line2.find("\"java.util").unwrap() + 1;
        assert!(n.definition(&xml, Position::new(2, fqn_col as u32)).is_empty());

        // The bare `HashMap` on line 3 still resolves to the project class:
        // the JDK miss above must not have spent the budget.
        let line3 = JDK_XML.lines().nth(3).unwrap();
        let bare_col = line3.find("\"HashMap\"").unwrap() + 1;
        let got = n.definition(&xml, Position::new(3, bare_col as u32));
        assert_eq!(got.len(), 1);
        assert!(got[0].path.ends_with("vo/HashMap.java"), "{}", got[0].path);

        // And the FQN miss never entered the bare-name budget either: 16 more
        // distinct project types still resolve in the same editor call.
        let mut many = String::from("<?xml version=\"1.0\"?>\n<mapper namespace=\"many\">\n");
        for i in 0..16 {
            many.push_str(&format!("  <select id=\"s{i}\" parameterType=\"T{i}\">SELECT 1</select>\n"));
        }
        many.push_str("</mapper>\n");
        for i in 0..16 {
            host.add_file(&format!("src/main/java/p/T{i}.java"), &format!("package p;\n\npublic class T{i} {{\n}}\n"));
        }
        let many_doc = doc("/project/src/main/resources/mapper/many.xml", "xml", &many);
        let mut n = Navigator::default();
        assert_eq!(n.links(&many_doc).len(), 16, "every JDK-free type resolves in one call");
    }

    /// The index resolves type references through the graph: every class
    /// defines its FQN key and its simple-name key, every XML type attribute
    /// references the name as spelled — a bare `resultType="User"` matches
    /// every same-named class, an FQN only its exact one.
    #[test]
    fn indexes_type_definitions_and_references() {
        // A plain class in the project defines both keys.
        let _host = MockHost::install();
        let mut n = Navigator::default();
        let edges = n.index(&indexed("src/main/java/com/acme/User.java", "package com.acme;\n\npublic class User {\n}\n"));
        let (defs, _, _) = keys(&edges);
        assert_eq!(defs, ["type:User#", "type:com.acme.User#"]);

        // The XML's bare `resultType="User"` references the simple name.
        let edges = n.index(&indexed("/project/src/main/resources/mapper/UserMapper.xml", XML));
        let (_, refs, _) = keys(&edges);
        assert_eq!(refs, ["type:User#"]);

        // A dotted value references the FQN only.
        let fqn = XML.replace("resultType=\"User\"", "resultType=\"com.acme.User\"");
        let edges = n.index(&indexed("/project/src/main/resources/mapper/UserMapper.xml", &fqn));
        let (_, refs, _) = keys(&edges);
        assert_eq!(refs, ["type:com.acme.User#"]);

        // A file without a package line defines no type keys: the FQN the
        // indexer would build is unknowable from the text alone.
        let edges = n.index(&indexed("src/main/java/User.java", "public class User {\n}\n"));
        let (defs, _, _) = keys(&edges);
        assert!(defs.is_empty());
    }

    /// A class's fields and getters, as `class_members` reads them: field
    /// declarations (`with` and without an initializer), `get`/`is` getters
    /// whose property is the first `return <name>;` of the body (else the
    /// getter's name decapitalized), while static blocks, inner classes and
    /// unrelated methods contribute nothing, and duplicates stay unique.
    #[test]
    fn reads_class_members() {
        const CLASS: &str = concat!(
            "package com.acme;\n",                                                    // 0
            "public class User {\n",                                                  // 1
            "    private long id;\n",                                                 // 2
            "    private String name = \"x\";\n",                                     // 3
            "    public static User STATIC_REF;\n",                                   // 4
            "    static {\n",                                                         // 5
            "        int boot = 1;\n",                                                // 6
            "    }\n",                                                                // 7
            "    public long getId() {\n",                                            // 8
            "        return id;\n",                                                   // 9
            "    }\n",                                                                // 10
            "    public boolean isEmpty() { return name == null; }\n",                // 11
            "    public String getName() {\n",                                        // 12
            "        // return ghost;\n",                                            // 13
            "        return name;\n",                                                 // 14
            "    }\n",                                                                // 15
            "    public User withId(long id) {\n",                                    // 16
            "        this.id = id;\n",                                                // 17
            "        return this;\n",                                                 // 18
            "    }\n",                                                                // 19
            "    public class Inner {\n",                                             // 20
            "        int inner = 1;\n",                                               // 21
            "    }\n",                                                                // 22
            "    public String describe() { return \"id\"; }\n",                      // 23
            "}\n",                                                                    // 24
        );
        let members = class_members(CLASS, "User");
        let names: Vec<&str> = members.iter().map(|m| m.name.as_str()).collect();
        // `STATIC_REF` is a field like the rest; `getId` dedupes against the
        // `id` field it returns; the inner class's `inner` is skipped.
        assert_eq!(names, ["id", "name", "STATIC_REF", "empty"]);
        let empty = members.iter().find(|m| m.name == "empty").unwrap();
        assert_eq!(empty.range, Range::new(Position::new(11, 21), Position::new(11, 26)));
        // The `name` property dedupes against the field caught first: its
        // range is the field's (line 3), not the getter's `return name;`.
        let name = members.iter().find(|m| m.name == "name").unwrap();
        assert_eq!(name.range, Range::new(Position::new(3, 19), Position::new(3, 23)));
        // A class the file does not declare has no members.
        assert!(class_members(CLASS, "Missing").is_empty());
    }

    /// `property="id"` in a resultMap of `User` jumps to the field, in the
    /// class file the type search found; the index side resolves the same
    /// pair through the graph (`prop:` keys).
    #[test]
    fn navigates_properties_to_members() {
        const USER_CLASS: &str = concat!(
            "package com.acme;\n",              // 0
            "public class User {\n",            // 1
            "    private long id;\n",           // 2
            "    private String userName;\n",   // 3
            "    public long getId() {\n",      // 4
            "        return id;\n",             // 5
            "    }\n",                          // 6
            "    public String getUserName() {\n", // 7
            "        return userName;\n",       // 8
            "    }\n",                          // 9
            "}\n",                              // 10
        );
        const PROPS_XML: &str = concat!(
            "<?xml version=\"1.0\"?>\n",                                        // 0
            "<mapper namespace=\"com.acme.UserMapper\">\n",                     // 1
            "  <resultMap id=\"userMap\" type=\"User\">\n",                     // 2
            "    <id property=\"id\" column=\"user_id\"/>\n",                   // 3
            "    <result property=\"userName\" column=\"user_name\"/>\n",       // 4
            "    <result property=\"ghost\" column=\"ghost\"/>\n",              // 5
            "  </resultMap>\n",                                                 // 6
            "</mapper>\n",                                                      // 7
        );
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/User.java", USER_CLASS);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", PROPS_XML);
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();
        let xml = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", PROPS_XML);

        // `property="id"` → the field (line 2), `property="userName"` → the
        // getter's returned field (line 3, deduped against the field the
        // member scan caught first); a property of no member links nowhere.
        let line = PROPS_XML.lines().nth(3).unwrap();
        let col = line.find("\"id\"").unwrap() + 1;
        let got = n.definition(&xml, Position::new(3, col as u32));
        assert_eq!(got.len(), 1);
        assert!(got[0].path.ends_with("User.java"), "{}", got[0].path);
        assert_eq!(got[0].range, Range::new(Position::new(2, 17), Position::new(2, 19)));
        let line = PROPS_XML.lines().nth(4).unwrap();
        let col = line.find("\"userName\"").unwrap() + 1;
        let got = n.definition(&xml, Position::new(4, col as u32));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].range, Range::new(Position::new(3, 19), Position::new(3, 27)));
        let line = PROPS_XML.lines().nth(5).unwrap();
        let col = line.find("\"ghost\"").unwrap() + 1;
        assert!(n.definition(&xml, Position::new(5, col as u32)).is_empty());

        // The index publishes the same pair: the class defines
        // `prop:com.acme.User.id#` (and `userName`), the XML references it.
        let mut n = Navigator::default();
        let edges = n.index(&indexed("src/main/java/com/acme/User.java", USER_CLASS));
        let (defs, _, _) = keys(&edges);
        assert!(
            defs.contains(&"prop:com.acme.User.id#".to_owned()) && defs.contains(&"prop:com.acme.User.userName#".to_owned()),
            "{defs:?}"
        );
        let edges = n.index(&indexed("/project/src/main/resources/mapper/UserMapper.xml", PROPS_XML));
        let (_, refs, _) = keys(&edges);
        assert_eq!(refs, ["prop:User.ghost#", "prop:User.id#", "prop:User.userName#", "type:User#"]);
    }

    /// `<association select="…">` / `<collection select="…">` names another
    /// statement: a bare id in this namespace, a dotted one in another
    /// mapper's; the index side references the same `stmt:` keys.
    #[test]
    fn navigates_nested_statement_calls() {
        const ORDERS_XML: &str = concat!(
            "<?xml version=\"1.0\"?>\n",                                                   // 0
            "<mapper namespace=\"com.acme.OrderMapper\">\n",                               // 1
            "  <resultMap id=\"orderMap\" type=\"Order\">\n",                              // 2
            "    <collection property=\"items\" ofType=\"OrderItem\" select=\"findItems\"/>\n", // 3
            "    <association property=\"buyer\" javaType=\"Buyer\" select=\"com.acme.UserMapper.findById\"/>\n", // 4
            "  </resultMap>\n",                                                            // 5
            "  <select id=\"findItems\" resultType=\"OrderItem\">SELECT 1</select>\n",     // 6
            "</mapper>\n",                                                                 // 7
        );
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/OrderMapper.java", "package com.acme;\npublic interface OrderMapper {\n}\n");
        add_mapper(&host, "src/main/resources/mapper/OrderMapper.xml", ORDERS_XML);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", XML);
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();
        let xml = doc("/project/src/main/resources/mapper/OrderMapper.xml", "xml", ORDERS_XML);

        // The bare `select="findItems"` → this file's `<select id="findItems">`.
        let line = ORDERS_XML.lines().nth(3).unwrap();
        let col = line.find("\"findItems\"").unwrap() + 1;
        let got = n.definition(&xml, Position::new(3, col as u32));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].path, xml.path);
        assert_eq!(got[0].range, parse_xml(ORDERS_XML).statements[0].range);

        // The dotted `select="com.acme.UserMapper.findById"` → the other
        // mapper's statement id.
        let line = ORDERS_XML.lines().nth(4).unwrap();
        let col = line.find("\"com.acme").unwrap() + 1;
        let got = n.definition(&xml, Position::new(4, col as u32));
        assert_eq!(got.len(), 1);
        assert!(got[0].path.ends_with("UserMapper.xml"), "{}", got[0].path);
        assert_eq!(got[0].range, parse_xml(XML).statements[0].range);

        // The index: both calls reference `stmt:` keys spelled in full.
        let mut n = Navigator::default();
        let edges = n.index(&indexed("/project/src/main/resources/mapper/OrderMapper.xml", ORDERS_XML));
        let (_, refs, _) = keys(&edges);
        assert!(
            refs.contains(&"stmt:com.acme.OrderMapper.findItems#".to_owned())
                && refs.contains(&"stmt:com.acme.UserMapper.findById#".to_owned()),
            "{refs:?}"
        );
    }

    fn result_setup() -> MockHost {
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserMapper.java", RESULT_JAVA);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", RESULT_XML);
        host.add_file("pom.xml", "<project/>");
        host
    }

    /// OGNL expressions (`<if test>`, `<when test>`, `<bind value>`,
    /// `<foreach collection>`) are captured with their owner type, and the
    /// expression's first identifier jumps to the parameter type's property:
    /// on the interactive path as a link on the identifier itself, in the
    /// index as a `prop:` reference with the same narrow range.
    #[test]
    fn navigates_ognl_roots_to_members() {
        const OGNL_XML: &str = concat!(
            "<?xml version=\"1.0\"?>\n",                                                  // 0
            "<mapper namespace=\"com.acme.QueryMapper\">\n",                              // 1
            "  <select id=\"find\" parameterType=\"com.acme.Query\">\n",                  // 2
            "    select * from t\n",                                                      // 3
            "    <where>\n",                                                              // 4
            "      <if test=\"name != null\">and name = #{name}</if>\n",                  // 5
            "      <if test=\"user.age &gt; 18\">and adult</if>\n",                      // 6
            "      <foreach collection=\"ids\" open=\"(\" close=\")\">#{id}</foreach>\n", // 7
            "      <bind name=\"pat\" value=\"'%' + user.name + '%'\"/>\n",               // 8
            "      <if test=\"@com.acme.Util@ok()\">and x</if>\n",                        // 9
            "    </where>\n",                                                             // 10
            "  </select>\n",                                                              // 11
            "</mapper>\n",                                                                // 12
        );
        const QUERY_CLASS: &str = concat!(
            "package com.acme;\n",           // 0
            "public class Query {\n",        // 1
            "    private String name;\n",    // 2
            "    private User user;\n",      // 3
            "    private java.util.List<Long> ids;\n", // 4
            "}\n",                           // 5
        );
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/Query.java", QUERY_CLASS);
        add_mapper(&host, "src/main/resources/mapper/QueryMapper.xml", OGNL_XML);
        host.add_file("pom.xml", "<project/>");

        // The parse: five OGNL values, each owned by `com.acme.Query` (the
        // statement's `parameterType`); the static `@…@` expression too — the
        // root search rejects it later.
        let xml_parsed = parse_xml(OGNL_XML);
        assert_eq!(
            xml_parsed.ognl_refs.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["name != null", "user.age &gt; 18", "ids", "'%' + user.name + '%'", "@com.acme.Util@ok()"]
        );
        assert!(xml_parsed.ognl_owners.iter().all(|o| o.as_deref() == Some("com.acme.Query")));
        // The root identifier of each expression, with its offset in
        // characters: the entity `&gt;` counts for the columns it shows, the
        // string literal in the `bind` is stepped over so the `user` inside
        // stays the root, the static `@…@` names a class, not a property.
        assert_eq!(ognl_root("name != null"), Some((0, "name".to_owned())));
        assert_eq!(ognl_root("user.age &gt; 18"), Some((0, "user".to_owned())));
        assert_eq!(ognl_root("18 &gt; user.age"), Some((8, "user".to_owned())));
        assert_eq!(ognl_root("'%' + user.name + '%'"), Some((6, "user".to_owned())));
        assert_eq!(ognl_root("&quot;x&quot; == user.name"), Some((17, "user".to_owned())));
        assert_eq!(ognl_root("@com.acme.Util@ok()"), None);
        assert_eq!(ognl_root("100 != total"), Some((7, "total".to_owned())), "a number is skipped, the property behind it is the root");

        let mut n = Navigator::default();
        let xml = doc("/project/src/main/resources/mapper/QueryMapper.xml", "xml", OGNL_XML);
        // `name` in `test="name != null"` (line 5, value starts at col 16) →
        // the field.
        let got = n.definition(&xml, Position::new(5, 16));
        assert_eq!(got.len(), 1);
        assert!(got[0].path.ends_with("Query.java"), "{}", got[0].path);
        assert_eq!(got[0].range, Range::new(Position::new(2, 19), Position::new(2, 23)));
        // `user` in `test="user.age &gt; 18"` → the `user` field; `age` (a
        // property of User, not Query) does not resolve here.
        let got = n.definition(&xml, Position::new(6, 16));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].range, Range::new(Position::new(3, 17), Position::new(3, 21)));
        assert!(n.definition(&xml, Position::new(6, 21)).is_empty());
        // `ids` in `collection="ids"` (value starts at col 27) → the field.
        let got = n.definition(&xml, Position::new(7, 27));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].range, Range::new(Position::new(4, 33), Position::new(4, 36)));
        // The static `@com.acme.Util@ok()` links nowhere.
        assert!(n.definition(&xml, Position::new(9, 20)).is_empty());

        // The index: the identifier ranges are published, not the whole
        // expressions.
        let mut n = Navigator::default();
        let edges = n.index(&indexed("src/main/java/com/acme/Query.java", QUERY_CLASS));
        let (defs, _, _) = keys(&edges);
        for key in ["prop:com.acme.Query.name#", "prop:com.acme.Query.user#", "prop:com.acme.Query.ids#"] {
            assert!(defs.contains(&key.to_owned()), "{defs:?}");
        }
        let edges = n.index(&indexed("/project/src/main/resources/mapper/QueryMapper.xml", OGNL_XML));
        let id = edges.references.iter().find(|a| a.key == "prop:com.acme.Query.name#").unwrap();
        assert_eq!(id.range, Range::new(Position::new(5, 16), Position::new(5, 20)));
        let user = edges.references.iter().find(|a| a.key == "prop:com.acme.Query.user#").unwrap();
        assert_eq!(user.range, Range::new(Position::new(6, 16), Position::new(6, 20)));
        let ids = edges.references.iter().find(|a| a.key == "prop:com.acme.Query.ids#").unwrap();
        assert_eq!(ids.range, Range::new(Position::new(7, 27), Position::new(7, 30)));
    }

    #[test]
    fn parses_result_map_refs_and_ids() {
        let java = parse_java(RESULT_JAVA);
        let refs: Vec<_> =
            java.result_refs.iter().map(|r| (java.methods[r.method].0.name.as_str(), r.name.name.as_str())).collect();
        assert_eq!(refs, [("findById", "userMap"), ("findOrder", "orderMap")]);
        let ids: Vec<_> =
            java.result_ids.iter().map(|(m, d)| (java.methods[*m].0.name.as_str(), d.name.as_str())).collect();
        assert_eq!(ids, [("findOrder", "orderMap")]);
        let xml = parse_xml(RESULT_XML);
        assert_eq!(xml.result_maps.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["userMap", "extraMap"]);
        assert_eq!(xml.result_map_refs.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["userMap"]);
    }

    /// `@ResultMap("…")` jumps to the XML `<resultMap>`, or to the
    /// `@Results(id = "…")` in the same file; `resultMap="…"` in XML jumps to
    /// the `<resultMap>`. All three get gutter markers.
    #[test]
    fn navigates_result_map_refs() {
        let _host = result_setup();
        let mut n = Navigator::default();
        let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", RESULT_JAVA);
        let xml = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", RESULT_XML);

        // `@ResultMap("userMap")` → the XML `<resultMap id="userMap">`.
        let line = RESULT_JAVA.lines().nth(7).unwrap();
        let col = line.find("\"userMap\"").unwrap() + 2;
        let got = n.definition(&java, Position::new(7, col as u32));
        let want = parse_xml(RESULT_XML).result_maps[0].range;
        assert_eq!(got, vec![Location { path: xml.path.clone(), range: want }]);

        // `@ResultMap("orderMap")` → the `@Results(id = "orderMap")` above.
        let line = RESULT_JAVA.lines().nth(14).unwrap();
        let col = line.find("\"orderMap\"").unwrap() + 2;
        let got = n.definition(&java, Position::new(14, col as u32));
        let want = parse_java(RESULT_JAVA).result_ids[0].1.range;
        assert_eq!(got, vec![Location { path: java.path.clone(), range: want }]);

        // `resultMap="userMap"` in XML → the `<resultMap>` in the same file.
        let line = RESULT_XML.lines().nth(6).unwrap();
        let col = line.find("resultMap=\"userMap\"").unwrap() + 12;
        let got = n.definition(&xml, Position::new(6, col as u32));
        let want = parse_xml(RESULT_XML).result_maps[0].range;
        assert_eq!(got, vec![Location { path: xml.path.clone(), range: want }]);

        let mut markers: Vec<_> = n.line_markers(&java).into_iter().map(|m| (m.line, m.tooltip)).collect();
        markers.sort();
        assert_eq!(
            markers,
            [
                (7, "Go to UserMapper.xml: userMap".to_owned()),
                (8, "Go to UserMapper.xml: findById".to_owned()),
                (14, "Go to UserMapper.findOrder(): orderMap".to_owned())
            ]
        );
        let markers = n.line_markers(&xml);
        assert_eq!(
            markers.iter().map(|m| (m.line, m.tooltip.as_str())).collect::<Vec<_>>(),
            [(1, "Go to interface UserMapper"), (6, "Go to UserMapper.findById()"), (6, "Go to resultMap userMap")]
        );
    }

    /// Inside `@ResultMap("…")`: annotation `@Results` ids and XML
    /// `<resultMap>` ids, merged and sorted — even while the string is still
    /// unterminated.
    #[test]
    fn completes_result_map_ids() {
        let _host = result_setup();
        let mut n = Navigator::default();
        // Still typing: the string is unterminated.
        let text = RESULT_JAVA.replace("@ResultMap(\"userMap\")", "@ResultMap(\"user");
        let typing = doc("/project/src/main/java/com/acme/UserMapper.java", "java", &text);
        let line = text.lines().nth(7).unwrap();
        let col = line.find("\"user").unwrap() + 1 + 4;
        let items = n.completion(&typing, Position::new(7, col as u32), None);
        assert_eq!(items.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["userMap"]);
        // Just opened the string: every known id.
        let text = RESULT_JAVA.replace("@ResultMap(\"userMap\")", "@ResultMap(\"");
        let opened = doc("/project/src/main/java/com/acme/UserMapper.java", "java", &text);
        let line = text.lines().nth(7).unwrap();
        let col = line.find("ResultMap(\"").unwrap() + 11;
        let items = n.completion(&opened, Position::new(7, col as u32), None);
        assert_eq!(items.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["extraMap", "orderMap", "userMap"]);
        // Closed string, cursor inside: the recorded range.
        let closed = doc("/project/src/main/java/com/acme/UserMapper.java", "java", RESULT_JAVA);
        let line = RESULT_JAVA.lines().nth(7).unwrap();
        let col = line.find("\"userMap\"").unwrap() + 1 + 2;
        let items = n.completion(&closed, Position::new(7, col as u32), None);
        assert_eq!(items.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["userMap"]);
    }

    #[test]
    fn positions_agree_with_the_sdk_in_any_order() {
        let text = "a\n中文 😀 x\r\n\n  é\nlast";
        let mut positions = Positions::new(text);
        let boundaries: Vec<usize> = (0..=text.len()).filter(|&i| text.is_char_boundary(i)).collect();
        let order = boundaries.iter().chain(boundaries.iter().rev()).chain(boundaries.iter().step_by(3).rev());
        for &at in order.chain([0, text.len(), 5, 1, text.len()].iter()) {
            assert_eq!(positions.of(at), position(text, at), "at {at}");
        }
    }

    /// Text a mapper may hold (or be crafted to hold) must not crash the plugin.
    #[test]
    fn odd_java_does_not_panic() {
        // A no-break space before the name: the char before it is 2 bytes.
        let java = parse_java("package a;\ninterface M {\n    User\u{00A0}findById(long id);\n}\n");
        assert_eq!(java.methods.iter().map(|(m, _)| m.name.as_str()).collect::<Vec<_>>(), ["findById"]);
        // A non-ASCII identifier among `@Results` arguments.
        let java = parse_java("interface M { @Results(é) User f(); @Results(id = 常量.ID, x = \"y\") User g(); }");
        assert_eq!(java.methods.len(), 2);
        // A string the annotation scanner reads as a char literal, ending in `\`.
        for text in [
            "package a;\ninterface M {\n  @Select('\"' \\) void f();\n}",
            "interface M { @Select(/*\"*/ \\) void f(); }",
        ] {
            parse_java(text);
        }
        assert_eq!(skip_string(b"\"a\\", 0), 3);
    }

    #[test]
    fn a_tag_without_its_end_stops_at_the_next() {
        let xml = parse_xml("<mapper namespace=\"a.B\"\n<select id=\"x\"\n<sql id=\"y\"/>");
        assert_eq!(xml.namespace.map(|n| n.name).as_deref(), Some("a.B"));
        assert_eq!(xml.statements.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["x"]);
        assert_eq!(xml.sql_fragments[0].range, Range::new(Position::new(2, 9), Position::new(2, 10)));
        // Many unclosed tags parse in one pass, not one pass per tag.
        let many = "<select id=\"a\" ".repeat(50_000);
        assert_eq!(parse_xml(&many).statements.len(), 50_000);
    }

    #[test]
    fn completion_before_an_unclosed_parameter_on_an_earlier_line() {
        let _host = setup();
        let text = "<mapper namespace=\"com.acme.UserMapper\">\n  <select id=\"findById\">\n    where id = #{i\nx";
        let xml = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", text);
        assert!(Navigator::default().completion(&xml, Position::new(3, 0), None).is_empty());
    }

    #[test]
    fn namespaces_are_searched_and_globbed_literally() {
        let pattern = namespace_query("a|b.x[0]").pattern;
        assert!(pattern.contains(r"a\|b\.x\[0\]"), "{pattern}");
        let _host = setup();
        let project = host::projects().unwrap().remove(0);
        let mut navigator = Navigator::default();
        assert!(navigator.interface_for(&project, "com.acme.UserMapper").is_some());
        assert!(navigator.interface_for(&project, "com.*.UserMapper").is_none());
        assert!(navigator.interface_for(&project, "").is_none());
    }

    #[test]
    fn a_project_contains_only_its_own_paths() {
        assert!(is_under("/proj/a.xml", "/proj"));
        assert!(is_under("/proj/a.xml", "/proj/"));
        assert!(is_under("C:\\proj\\a.xml", "C:\\proj"));
        assert!(is_under("/proj", "/proj"));
        assert!(!is_under("/proj-x/a.xml", "/proj"));
    }

    #[test]
    fn a_file_naming_many_mappers_looks_up_a_few() {
        let host = MockHost::install();
        let searches = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = searches.clone();
        host.on_search(move |_, _| {
            count.set(count.get() + 1);
            Ok(TextSearch { matches: Vec::new(), limit_hit: false })
        });
        let refs: String = (0..200).map(|n| format!("  <include refid=\"ns{n}.x\"/>\n")).collect();
        let text = format!("<mapper namespace=\"a.Self\">\n{refs}</mapper>\n");
        let xml = doc("/project/src/m.xml", "xml", &text);
        assert!(Navigator::default().line_markers(&xml).is_empty());
        assert_eq!(searches.get(), MAX_OTHER_MAPPERS);
    }

    const SERVICE: &str = concat!(
        "package com.acme;\n\n",
        "public class UserService {\n",
        "    public Object query(Object params) {\n",
        "        return getSqlSession().selectList(\"com.acme.UserMapper.findById\", params);\n",
        "    }\n\n",
        "    public int save(Object user) {\n",
        "        return getSqlSession().insert(\"com.acme.UserMapper.insert\", user);\n",
        "    }\n\n",
        "    public void gone(Object id) {\n",
        "        // session.delete(\"com.acme.UserMapper.findById\", id);\n",
        "        getSqlSession().selectList(\"missingMapper.gone\", id);\n",
        "        getSqlSession().selectList(\"com.acme.UserMapper.nostmt\", id);\n",
        "    }\n",
        "}\n"
    );

    fn service_setup() -> MockHost {
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserService.java", SERVICE);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", XML);
        host.add_file("pom.xml", "<project/>");
        host
    }

    /// The default call methods, as tests pass them to `parse_calls`.
    fn methods() -> Vec<String> {
        CALL_METHODS.iter().map(|m| (*m).to_owned()).collect()
    }

    /// The default receiver classes, as tests pass them to `parse_calls`.
    fn classes() -> Vec<String> {
        CALL_CLASSES.iter().map(|c| (*c).to_owned()).collect()
    }

    /// `parse_calls` finds the `ns.id` strings of `SqlSession`-style calls in
    /// ordinary classes, skipping comments, other strings and non-call words.
    #[test]
    fn parses_statement_calls() {
        let methods = methods();
        let classes = classes();
        let calls = parse_calls(SERVICE, &methods, &classes);
        assert_eq!(
            calls.iter().map(|c| c.statement.0.as_str()).collect::<Vec<_>>(),
            ["com.acme.UserMapper.findById", "com.acme.UserMapper.insert", "missingMapper.gone", "com.acme.UserMapper.nostmt"],
            "the commented-out delete is skipped"
        );
        // A bare call (no receiver) names no class: with classes configured it
        // does not count, an empty setting counts it.
        let got = parse_calls("selectList(\"userMapper.querylist\", params)", &methods, &[]);
        assert_eq!(got.iter().map(|c| c.statement.0.as_str()).collect::<Vec<_>>(), ["userMapper.querylist"]);
        assert!(parse_calls("selectList(\"userMapper.querylist\", params)", &methods, &classes).is_empty());
        assert!(
            parse_calls("session.selectList(\"userMapper.\", params)", &methods, &classes).is_empty(),
            "an id never ends in a dot"
        );
        assert!(parse_calls("session.selectList(ns.id)", &methods, &classes).is_empty(), "not a string literal");
        assert!(parse_calls("insert(userMapper.querylist, x)", &methods, &classes).is_empty(), "no `(` before the string");
        // A multibyte string before the call must not panic or hide the call.
        let got = parse_calls("String s = \"中文😀\";\nsession.selectOne(\"ns.find\", p);", &methods, &classes);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].statement.0, "ns.find");
        // The user's configured methods are honored, the defaults dropped
        // (any receiver, so no class gate in the way).
        assert!(parse_calls("s.selectList(\"a.b\", p)", &["query".to_owned()], &[]).is_empty());
        assert_eq!(parse_calls("s.query(\"a.b\", p)", &["query".to_owned()], &[]).len(), 1);
        // A string-array setting parses; malformed JSON does not.
        assert_eq!(parse_string_array(r#"["a", "b"]"#).unwrap(), ["a", "b"]);
        assert_eq!(parse_string_array("[]").unwrap(), Vec::<String>::new());
        assert!(parse_string_array("selectList").is_none());
        assert!(parse_string_array(r#"["a", b]"#).is_none());
    }

    /// The receiver classes gate the matching: a call on (or returning) a
    /// configured class counts, one on an unrelated receiver does not; an
    /// empty setting counts any receiver.
    #[test]
    fn receiver_classes_gate_statement_calls() {
        let methods = methods();
        let classes = classes();
        let find = |text: &str, cs: &[String]| -> Vec<String> {
            parse_calls(text, &methods, cs).into_iter().map(|c| c.statement.0).collect()
        };
        // The default classes match: a receiver named like one (whole chain or
        // its tail, either direction).
        assert_eq!(find("session.selectList(\"a.b\", p);", &classes), ["a.b"], "SqlSession's tail");
        assert_eq!(find("template.selectList(\"a.b\", p);", &classes), ["a.b"], "SqlSessionTemplate's tail");
        assert_eq!(
            find("getSqlSession().selectList(\"a.b\", p);", &classes),
            ["a.b"],
            "the getter of a configured class counts"
        );
        assert_eq!(
            find("helper.getSqlSession().selectList(\"a.b\", p);", &classes),
            ["a.b"],
            "a chain's getter segment counts"
        );
        assert_eq!(
            find("sqlSession.insert(\"a.b\", u);", &classes),
            ["a.b"],
            "a field named like a configured class's simple name counts"
        );
        // `userMapper` matches none of the default classes (`SqlSession`,
        // `SqlSessionTemplate`, `SqlSessionFactory`): a BaseMapper field is
        // not a session, and its statement calls are the interface's job.
        assert!(find("userMapper.insert(\"a.b\", u);", &classes).is_empty());
        // An unrelated receiver does not match a configured class.
        assert!(find("cache.delete(\"a.b\", p);", &classes).is_empty());
        // A bare call names no receiver: with classes configured it does not
        // count (only an empty setting counts any receiver).
        assert!(find("selectList(\"a.b\", p);", &classes).is_empty());
        // An empty setting means any receiver counts, as before the setting.
        assert_eq!(find("anything.selectList(\"a.b\", p);", &[]), ["a.b"]);
        // Case-insensitive, on the shorter side ≥ 4 chars: a name that merely
        // contains a configured one is no match.
        assert!(find("sqlSessionTemplate2.selectList(\"a.b\", p);", &["SqlSessionTemplate".to_owned()]).is_empty());
        assert_eq!(find("sqlsessiontemplate.selectList(\"a.b\", p);", &classes), ["a.b"]);
        // A chain broken over lines still names its receiver.
        assert_eq!(
            find("this.getSqlSession()\n                .selectOne(\"a.b\", p);", &classes),
            ["a.b"],
            "the chain may wrap across lines"
        );
        assert_eq!(
            find("this.getSqlSession()\n                .selectOne(\n                        \"a.b\", p);", &classes),
            ["a.b"],
            "the argument list may start on the next line"
        );
        // Whitespace between segments is legal Java (`this .selectList`) and
        // counts; a chain cut by any other character does not name a receiver.
        assert_eq!(find("this .getSqlSession().selectList(\"a.b\", p);", &classes), ["a.b"]);
        assert!(find("this.total.selectList(\"a.b\", p);", &classes).is_empty());
    }

    /// A statement-call string jumps to the XML statement's `id`, and the
    /// call's line gets a gutter marker; calls with no XML resolve to nothing.
    #[test]
    fn navigates_statement_calls() {
        let _host = service_setup();
        let mut n = Navigator::default();
        let doc = doc("/project/src/main/java/com/acme/UserService.java", "java", SERVICE);

        // Go to Definition on the string: `findById`'s `id` in the XML.
        let line = SERVICE.lines().nth(4).unwrap();
        let col = line.find("\"com.acme").unwrap() + 3;
        let got = n.definition(&doc, Position::new(4, col as u32));
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].path.ends_with("UserMapper.xml"), got[0].range.start),
            (true, Position::new(2, 14)),
            "the string jumps to the XML statement's id"
        );
        // Off the string there is nothing new.
        assert!(n.definition(&doc, Position::new(2, 4)).is_empty());

        // Gutter markers on the call lines that resolve; unresolved calls and
        // the comment get none.
        let lines: Vec<(u32, String)> = n
            .line_markers(&doc)
            .into_iter()
            .map(|m| (m.line, m.tooltip))
            .collect();
        assert_eq!(lines, [(4, "Go to UserMapper.xml: findById".to_owned()), (8, "Go to UserMapper.xml: insert".to_owned())]);
    }

    /// A class calling one mapper many times links every call site, and the
    /// mapper XML is read and parsed once (not once per call site): a file
    /// with dozens of calls used to outlast the editor call's deadline, and
    /// the IDE then dropped every marker of the file.
    #[test]
    fn links_every_call_site_of_a_busy_class() {
        let host = MockHost::install();
        host.add_file("src/main/resources/mapper/UserMapper.xml", &XML);
        let mut n = Navigator::default();
        let mut java = String::from("package service;\npublic class UserService {\n");
        for i in 0..20 {
            java.push_str(&format!("    Object q{i}(Object p) {{ return session.selectList(\"com.acme.UserMapper.findById\", p); }}\n"));
        }
        java.push_str("}\n");
        host.add_file("src/main/java/service/UserService.java", &java);
        let doc = doc("/project/src/main/java/service/UserService.java", "java", &java);
        let markers = n.line_markers(&doc);
        // One marker per call site, all pointing at the same statement.
        assert_eq!(markers.len(), 20, "every call site gets a marker: {markers:?}");
        for m in &markers {
            let target = m.target.as_ref().expect("a target");
            assert_eq!(target.path, "/project/src/main/resources/mapper/UserMapper.xml");
            assert_eq!(target.range.start.line, 2, "the target is the id's own line");
        }
        // The mapper was parsed once for the whole call, not once per call
        // site: the cache holds exactly one XML.
        assert_eq!(n.parsed.len(), 1, "the mapper XML is parsed once: {:?}", n.parsed.keys().collect::<Vec<_>>());
    }

    /// Typed calls jump straight to the XML: `userMapper.findById(id)` in a
    /// service whose field/parameter declares the mapper type gets a gutter
    /// arrow and Go to Definition on the method name — no detour through
    /// Mapper.java.
    #[test]
    fn navigates_typed_call_sites() {
        const SERVICE: &str = concat!(
            "package com.acme;\n",
            "import com.acme.UserMapper;\n",
            "public class UserService {\n",
            "    private UserMapper userMapper;\n",
            "    public User find(long id) {\n",
            "        return userMapper.findById(id);\n",
            "    }\n",
            "    public void save(User u) {\n",
            "        this.userMapper.insert(u);\n",
            "    }\n",
            "}\n",
        );
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserMapper.java", JAVA);
        host.add_file("src/main/java/com/acme/UserService.java", SERVICE);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", XML);
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();
        let svc = doc("/project/src/main/java/com/acme/UserService.java", "java", SERVICE);
        // Gutter arrows on both call lines, pointing at the XML ids.
        let markers = n.line_markers(&svc);
        assert_eq!(
            markers.iter().map(|m| (m.line, m.tooltip.as_str())).collect::<Vec<_>>(),
            [(5, "Go to UserMapper.xml: findById"), (8, "Go to UserMapper.xml: insert")],
            "the method names of the typed calls link straight to the XML: {markers:?}"
        );
        // The marker's target really is the XML statement's id.
        let target = markers[0].target.as_ref().unwrap();
        assert_eq!(target.path, "/project/src/main/resources/mapper/UserMapper.xml");
        assert_eq!(target.range.start, Position::new(2, 14));
        // Go to Definition on the method name itself.
        let line = SERVICE.lines().nth(5).unwrap();
        let col = line.find("findById").unwrap() as u32 + 2;
        let got = n.definition(&svc, Position::new(5, col));
        assert_eq!(got.len(), 1, "Ctrl+click on the method name jumps to the XML: {got:?}");
        assert_eq!(got[0].path, "/project/src/main/resources/mapper/UserMapper.xml");
        assert_eq!(got[0].range.start, Position::new(2, 14));
    }

    /// The typed-call scan's negatives: calls on receivers with no same-file
    /// mapper-typed declaration, parameter declarations, locals, Kotlin
    /// `name: Type` properties, control-flow words and the string-call
    /// methods — the ones that must not claim a site or must resolve.
    #[test]
    fn parses_typed_call_sites_and_declarations() {
        // Method-name shapes that are not calls on a receiver.
        let sites = parse_call_sites("if (x) { foo(); } return bar(baz());");
        assert!(sites.is_empty(), "control-flow words and bare calls have no receiver: {sites:?}");
        // A string-call method on a receiver is still a typed call shape —
        // the string-call and typed-call features gate separately (a
        // declaration must name the receiver's type for the site to resolve).
        let sites = parse_call_sites("session.selectList(\"a.b\", p);");
        assert_eq!(sites.len(), 1, "a receiver call is a site whatever its method is called: {sites:?}");
        assert_eq!(sites[0].receiver, "session");
        assert_eq!(sites[0].name, "selectList");
        // A receiver call is found with its range on the method name.
        let sites = parse_call_sites("this.userMapper\n    .findById(id);");
        assert_eq!(sites.len(), 1, "a wrapped chain is one site: {sites:?}");
        assert_eq!(sites[0].receiver, "this.userMapper");
        assert_eq!(sites[0].name, "findById");
        assert_eq!(sites[0].range.start, Position::new(1, 5));
        // Java declarations: a field, a parameter, a local.
        let decls = java_declarations(
            "class S {\n  private UserMapper userMapper;\n  User q(UserMapper mapper, Other other) {\n    UserMapper local = userMapper;\n    mapper.findById(local.getId());\n  }\n}",
        );
        let got: Vec<_> = decls.iter().map(|d| (d.name.as_str(), d.type_name.as_str())).collect();
        assert_eq!(
            got,
            [("userMapper", "UserMapper"), ("mapper", "UserMapper"), ("other", "Other"), ("local", "UserMapper")],
            "`receiver.method(` shapes must not read as declarations: {got:?}"
        );
        // Kotlin declarations: `name: Type` properties and parameters.
        let decls = kotlin_declarations(
            "class S(private val userMapper: UserMapper) {\n  fun q(mapper: com.acme.UserMapper?, other: Other) {\n    userMapper.findById(1)\n  }\n}",
        );
        let got: Vec<_> = decls.iter().map(|d| (d.name.as_str(), d.type_name.as_str())).collect();
        assert_eq!(got, [("userMapper", "UserMapper"), ("mapper", "UserMapper"), ("other", "Other")], "{got:?}");
    }

    /// Non-ASCII identifiers are legal Java/Kotlin and must not panic any
    /// scanner: every byte-walking pass steps whole UTF-8 code points, so
    /// `text[i..]` slices always start on a char boundary (the v0.7.2
    /// regression — `class Foo { int 计数; }` aborted indexing).
    #[test]
    fn scans_files_with_non_ascii_identifiers() {
        // The reviewer's exact fixture, through the public index entry point.
        let java = "package demo;\nclass Foo { int 计数; }\n";
        let mut n = Navigator::default();
        let edges = n.index(&indexed("/project/src/main/java/demo/Foo.java", java));
        let (defs, _, _) = keys(&edges);
        assert!(
            defs.iter().any(|k| k == "type:demo.Foo#" || k == "type:Foo#"),
            "the class is indexed despite the non-ASCII field: {defs:?}"
        );
        // The same through the declaration/getter scanners and both call-site
        // scans — every one meets the multi-byte identifier. `int 计数;` *is*
        // a `Type name` pair (`int` the type) — the point is no panic, and the
        // pair's harmless (no XML statement reads `tstmt:int.计数#`).
        assert!(type_declarations(java).iter().any(|d| d.name == "Foo"));
        assert_eq!(class_members(java, "Foo").len(), 1, "the field 计数 is a member");
        let decls = java_declarations(java);
        assert_eq!(decls.len(), 1, "`package demo;` pairs, `int 计数;` scans clean — no panic: {decls:?}");
        assert_eq!(decls[0].name, "demo");
        assert!(parse_call_sites(java).is_empty());
        assert!(parse_calls(java, &["selectList".to_owned()], &[]).is_empty());
        // A Unicode identifier inside a scanned body: the getter's `return`
        // walk and the Kotlin type scan.
        let getters = "class Foo { String getName() { return 名字; } String 名字; }\n";
        let members: Vec<_> = class_members(getters, "Foo").into_iter().map(|m| m.name).collect();
        assert_eq!(members, ["name", "名字"], "the getter names its property, the field keeps its name: {members:?}");
        let kotlin = "class S(private val userMapper: 用户映射) {\n  fun q() {\n    userMapper.findById(1)\n  }\n}\n";
        let decls = kotlin_declarations(kotlin);
        let got: Vec<_> = decls.iter().map(|d| (d.name.as_str(), d.type_name.as_str())).collect();
        assert_eq!(got, [("userMapper", "用户映射")], "the Kotlin type keeps its non-ASCII name: {got:?}");
        assert!(parse_call_sites(kotlin).iter().any(|s| s.name == "findById"));
    }

    /// Two methods with a same-named mapper parameter resolve independently:
    /// each call site's receiver names the declaration visible at it (the
    /// nearest earlier one), not the file's first match (the v0.7.2
    /// regression — `audits()`'s calls published the wrong mapper's keys).
    #[test]
    fn resolves_same_named_declarations_in_scope() {
        let java = concat!(
            "class Service {\n",
            "  void users(UserMapper mapper) { mapper.findById(1); }\n",
            "  void audits(AuditMapper mapper) { mapper.findById(2); }\n",
            "}\n",
        );
        // `java_declarations` records where each declaration sits — on the
        // declared *name* (`mapper`), the value the call's receiver matches.
        let decls = java_declarations(java);
        assert_eq!(decls[0].at, Position::new(1, 24), "the first parameter's position (the name)");
        assert_eq!(decls[1].at, Position::new(2, 26), "the second parameter's position (the name)");
        // The provider path: the two call sites link to their own XML.
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserMapper.java", JAVA);
        host.add_file("src/main/java/com/acme/AuditMapper.java", AUDIT_JAVA);
        host.add_file("src/main/java/com/acme/Service.java", java);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", XML);
        add_mapper(&host, "src/main/resources/mapper/AuditMapper.xml", AUDIT_XML);
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();
        let svc = doc("/project/src/main/java/com/acme/Service.java", "java", java);
        let markers = n.line_markers(&svc);
        assert_eq!(
            markers.iter().map(|m| m.tooltip.as_str()).collect::<Vec<_>>(),
            ["Go to UserMapper.xml: findById", "Go to AuditMapper.xml: findById"],
            "each method's call names its own parameter's mapper: {markers:?}"
        );
        // The index path: the second method's site publishes AuditMapper's
        // key, not UserMapper's.
        let edges = n.index(&indexed("/project/src/main/java/com/acme/Service.java", java));
        let (_, refs, _) = keys(&edges);
        assert_eq!(
            refs.iter().filter(|k| k.starts_with("tstmt:")).map(|k| k.as_str()).collect::<Vec<_>>(),
            ["tstmt:AuditMapper.findById#", "tstmt:UserMapper.findById#"],
            "the background index scopes the same way: {refs:?}"
        );
        // A call before the only declaration (a broken fragment's shape) still
        // resolves — the fallback keeps any match better than none.
        let early = visible_declaration(&decls, "mapper", Position::new(0, 0));
        assert_eq!(early.map(|d| d.type_name.as_str()), Some("UserMapper"), "the first declaration falls back");
    }

    /// A parameter stops shadowing a field when its method ends: the field the
    /// class declares is what a later method's call of the same receiver name
    /// sees. The declaration lookup bounds a parameter's visibility by its
    /// method body's close, so after `audits(AuditMapper mapper)` returns,
    /// `users()`'s `mapper` is the `UserMapper` field again — on both the
    /// provider path (line markers) and the index path (published keys).
    #[test]
    fn restores_a_field_after_a_shadowing_parameter_ends() {
        const SVC: &str = "class Service {\n    private UserMapper mapper;\n    void audits(AuditMapper mapper) { mapper.findById(1); }\n    void users() { mapper.findById(2); }\n}\n";
        // The scanner alone: the field has no block (file-wide), the
        // parameter's block closes with its method body.
        let decls = java_declarations(SVC);
        let field = decls.iter().find(|d| d.type_name == "UserMapper" && d.block.is_none());
        assert!(field.is_some(), "the field is file-wide: {decls:?}");
        let param = decls.iter().find(|d| d.type_name == "AuditMapper");
        assert_eq!(param.map(|d| d.block), Some(Some((2, 2))), "the parameter lives to its method body's close: {decls:?}");
        // The call in `users()` (line 3) sees the field, not the dead
        // parameter.
        assert_eq!(
            visible_declaration(&decls, "mapper", Position::new(3, 20)).map(|d| d.type_name.as_str()),
            Some("UserMapper"),
            "the field is visible again after the parameter's method ends"
        );
        // The provider path: `users()`'s call links to UserMapper.xml.
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserMapper.java", JAVA);
        host.add_file("src/main/java/com/acme/AuditMapper.java", AUDIT_JAVA);
        host.add_file("src/main/java/com/acme/Service.java", SVC);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", XML);
        add_mapper(&host, "src/main/resources/mapper/AuditMapper.xml", AUDIT_XML);
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();
        let svc = doc("/project/src/main/java/com/acme/Service.java", "java", SVC);
        let markers = n.line_markers(&svc);
        assert_eq!(
            markers.iter().map(|m| m.tooltip.as_str()).collect::<Vec<_>>(),
            ["Go to AuditMapper.xml: findById", "Go to UserMapper.xml: findById"],
            "audits() names its parameter's mapper, users() the field's again: {markers:?}"
        );
        // The index path: the two sites publish different mappers' keys.
        let edges = n.index(&indexed("/project/src/main/java/com/acme/Service.java", SVC));
        let (_, refs, _) = keys(&edges);
        assert_eq!(
            refs.iter().filter(|k| k.starts_with("tstmt:")).map(|k| k.as_str()).collect::<Vec<_>>(),
            ["tstmt:AuditMapper.findById#", "tstmt:UserMapper.findById#"],
            "the background index scopes the same way: {refs:?}"
        );
    }

    /// A local stops shadowing a field when its block ends, like a parameter
    /// does: `AuditMapper mapper = audit;` inside `audits()` must not be what
    /// `users()`'s `mapper.findById(2)` sees — that call belongs to the
    /// `UserMapper` field again. A local is bound to the block open around it
    /// the moment it is scanned (no body-brace await), so even a local in an
    /// inner block dies with that block.
    #[test]
    fn restores_a_field_after_a_shadowing_local_ends() {
        const SVC: &str = "class Service {\n    private UserMapper mapper;\n    void audits(AuditMapper audit) {\n        AuditMapper mapper = audit;\n        mapper.findById(1);\n    }\n    void users() { mapper.findById(2); }\n}\n";
        // The scanner alone: the local's block closes with `audits()`'s body,
        // the field stays file-wide.
        let decls = java_declarations(SVC);
        let local = decls.iter().find(|d| d.type_name == "AuditMapper" && d.name == "mapper");
        assert!(local.is_some(), "the local is scanned: {decls:?}");
        assert_eq!(local.unwrap().block, Some((2, 5)), "the local lives to its method body's close: {decls:?}");
        let field = decls.iter().find(|d| d.type_name == "UserMapper" && d.name == "mapper");
        assert_eq!(field.map(|d| d.block), Some(None), "the field is file-wide: {decls:?}");
        // The call in `users()` (line 6) sees the field, not the dead local.
        assert_eq!(
            visible_declaration(&decls, "mapper", Position::new(6, 22)).map(|d| d.type_name.as_str()),
            Some("UserMapper"),
            "the field is visible again after the local's method ends"
        );
        // The provider path: `users()`'s call links to UserMapper.xml.
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserMapper.java", JAVA);
        host.add_file("src/main/java/com/acme/AuditMapper.java", AUDIT_JAVA);
        host.add_file("src/main/java/com/acme/Service.java", SVC);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", XML);
        add_mapper(&host, "src/main/resources/mapper/AuditMapper.xml", AUDIT_XML);
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();
        let svc = doc("/project/src/main/java/com/acme/Service.java", "java", SVC);
        let markers = n.line_markers(&svc);
        assert_eq!(
            markers.iter().map(|m| m.tooltip.as_str()).collect::<Vec<_>>(),
            ["Go to AuditMapper.xml: findById", "Go to UserMapper.xml: findById"],
            "audits() names its local's mapper, users() the field's again: {markers:?}"
        );
        // The index path: `users()`'s site publishes UserMapper's key.
        let edges = n.index(&indexed("/project/src/main/java/com/acme/Service.java", SVC));
        let (_, refs, _) = keys(&edges);
        assert_eq!(
            refs.iter().filter(|k| k.starts_with("tstmt:")).map(|k| k.as_str()).collect::<Vec<_>>(),
            ["tstmt:AuditMapper.findById#", "tstmt:UserMapper.findById#"],
            "the background index scopes the same way: {refs:?}"
        );
    }

    /// A Kotlin service calling a Kotlin mapper interface by type resolves
    /// the same: `userMapper.findById(id)` jumps to the XML.
    #[test]
    fn navigates_typed_call_sites_in_kotlin() {
        const K_SVC: &str = "class UserService(private val userMapper: UserMapper) {\n    fun find(id: Long): User {\n        return userMapper.findById(id)\n    }\n}\n";
        let host = MockHost::install();
        host.add_file("src/main/kotlin/UserMapper.kt", KOTLIN);
        host.add_file("src/main/kotlin/UserService.kt", K_SVC);
        add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", XML);
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();
        let svc = doc("/project/src/main/kotlin/UserService.kt", "kotlin", K_SVC);
        let markers = n.line_markers(&svc);
        assert_eq!(
            markers.iter().map(|m| (m.line, m.tooltip.as_str())).collect::<Vec<_>>(),
            [(2, "Go to UserMapper.xml: findById")],
            "the Kotlin call site links to the XML: {markers:?}"
        );
        let got = n.definition(&svc, Position::new(2, 30));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].range.start, Position::new(2, 14));
    }

    /// The background index resolves typed calls: the service publishes
    /// `tstmt:{Simple}.{id}` references and markers, the XML defines the
    /// same keys, and a mapper interface's own file publishes none.
    #[test]
    fn indexes_typed_call_sites() {
        let _host = MockHost::install();
        let mut n = Navigator::default();
        // The XML defines the typed alias beside the full key.
        let edges = n.index(&indexed("/project/src/main/resources/mapper/UserMapper.xml", XML));
        let (_, refs, _) = keys(&edges);
        assert_eq!(refs, ["type:User#"]);
        let tdefs: Vec<_> = edges
            .definitions
            .iter()
            .filter(|a| a.key.starts_with("tstmt:"))
            .map(|a| a.key.as_str())
            .collect();
        assert_eq!(tdefs, ["tstmt:UserMapper.findById#", "tstmt:UserMapper.insert#"]);
        // The interface's own file: methods, but no typed call sites.
        let edges = n.index(&indexed("/project/src/main/java/com/acme/UserMapper.java", JAVA));
        let (defs, refs, _) = keys(&edges);
        assert!(refs.is_empty(), "the interface defines, never references: {refs:?}");
        assert!(defs.iter().all(|k| !k.starts_with("tstmt:")));
        // The service: one reference and marker per typed call site.
        const SERVICE: &str = concat!(
            "package com.acme;\n",
            "public class UserService {\n",
            "    private UserMapper userMapper;\n",
            "    public User find(long id) { return userMapper.findById(id); }\n",
            "    public void save(User u) { this.userMapper.insert(u); }\n",
            "    public Object raw(long id) { return session.selectList(\"com.acme.UserMapper.findById\", id); }\n",
            "}\n",
        );
        let edges = n.index(&indexed("/project/src/main/java/com/acme/UserService.java", SERVICE));
        let (_, refs, markers) = keys(&edges);
        assert_eq!(
            refs,
            ["stmt:com.acme.UserMapper.findById#", "tstmt:UserMapper.findById#", "tstmt:UserMapper.insert#"],
            "the string call keeps its full key, the typed calls publish the alias: {refs:?}"
        );
        assert_eq!(refs, markers, "call sites are markers too");
        // The reference sits on the method name, not the whole call.
        let site = edges.references.iter().find(|a| a.key == "tstmt:UserMapper.findById#").unwrap();
        assert_eq!(site.range.start, Position::new(3, 50));
    }

    /// An edited mapper XML is re-parsed: the cached parse of the old text
    /// must not be served after the file changed.
    #[test]
    fn reparses_an_edited_mapper() {
        let host = MockHost::install();
        host.add_file("src/main/resources/mapper/UserMapper.xml", &XML);
        let mut n = Navigator::default();
        let java = "package service;\npublic class UserService {\n    Object q(Object p) { return session.selectList(\"com.acme.UserMapper.findById\", p); }\n}\n";
        host.add_file("src/main/java/service/UserService.java", java);
        let doc = doc("/project/src/main/java/service/UserService.java", "java", java);
        assert_eq!(n.line_markers(&doc).len(), 1);

        // The XML changes: the statement id moves to another line.
        let changed = XML.replace("<select id=\"findById\"", "<select id=\"renamed\"");
        host.add_file("src/main/resources/mapper/UserMapper.xml", &changed);
        // Without invalidation the old parse would still answer.
        n.invalidate("/project/src/main/resources/mapper/UserMapper.xml");
        assert!(n.line_markers(&doc).is_empty(), "the renamed statement no longer resolves");
    }

    /// A namespace that is a simple name (no package prefix) still resolves:
    /// `xml_for` finds the XML named like it.
    #[test]
    fn navigates_calls_with_a_simple_namespace() {
        let host = MockHost::install();
        host.add_file(
            "src/main/java/service/UserService.java",
            "package service;\npublic class UserService {\n    Object q(Object p) { return session.selectList(\"userMapper.findById\", p); }\n}\n",
        );
        host.add_file("src/main/resources/mapper/userMapper.xml", &XML.replace("com.acme.UserMapper", "userMapper"));
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();
        let doc = doc(
            "/project/src/main/java/service/UserService.java",
            "java",
            "package service;\npublic class UserService {\n    Object q(Object p) { return session.selectList(\"userMapper.findById\", p); }\n}\n",
        );
        let markers = n.line_markers(&doc);
        assert_eq!(markers.iter().map(|m| m.tooltip.as_str()).collect::<Vec<_>>(), ["Go to userMapper.xml: findById"]);
    }

    /// Attributes with whitespace around the `=` (`id ="q"`, `id= "q"`) parse
    /// like `id="q"`; the name must be whole (`resultMap` is not
    /// `xresultMap`), and a same-named attribute elsewhere in the tag wins.
    #[test]
    fn parses_attributes_with_space_around_the_equals() {
        let xml = parse_xml("<mapper namespace=\"n\">\n  <select id =\"qAll\" resultType=\"User\">SELECT 1</select>\n  <select id= \"qTwo\" >SELECT 2</select>\n  <select resultid=\"no\" id=\"qThree\">SELECT 3</select>\n</mapper>\n");
        assert_eq!(xml.statements.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["qAll", "qTwo", "qThree"]);
    }

    /// A mapper XML in a sibling project root (a workspace group's module
    /// holding the resources while the callers sit in another) is found: the
    /// file's own project has no XML for the namespace, the other open
    /// project does.
    #[test]
    fn finds_an_xml_in_another_open_project() {
        let host = MockHost::install();
        host.add_file("src/main/java/service/UserService.java", SERVICE);
        host.add_file("pom.xml", "<project/>");
        // The XML lives in a sibling module root, with a file name unrelated
        // to the namespace.
        host.add_project("/project-web");
        let xml_path = "/project-web/src/main/resources/mapper/sqlmap.xml";
        host.add_file(xml_path, &XML);
        // The mock's search has no built-in index: answer namespace queries
        // with a match in the sibling project's XML, as the real host would.
        host.on_search(move |query, _| {
            assert!(query.regex && query.include == ["**/*.xml"], "{query:?}");
            let namespace = query.pattern.split(r#"["']"#).nth(1).unwrap_or_default().replace('\\', "");
            let line = XML.lines().position(|l| l.contains(&format!("namespace=\"{namespace}\"")));
            let matches = line
                .map(|line| TextMatch {
                    location: Location {
                        path: xml_path.to_owned(),
                        range: Range::new(Position::new(line as u32, 0), Position::new(line as u32, 0)),
                    },
                    line: String::new(),
                })
                .into_iter()
                .collect();
            Ok(TextSearch { matches, limit_hit: false })
        });
        let mut n = Navigator::default();
        let doc = doc("/project/src/main/java/com/acme/UserService.java", "java", SERVICE);
        let lines: Vec<(u32, String)> = n
            .line_markers(&doc)
            .into_iter()
            .map(|m| (m.line, m.tooltip))
            .collect();
        assert_eq!(lines, [(4, "Go to sqlmap.xml: findById".to_owned()), (8, "Go to sqlmap.xml: insert".to_owned())]);
        // Go to Definition works too, jumping into the sibling project's XML.
        let line = SERVICE.lines().nth(4).unwrap();
        let col = line.find("\"com.acme").unwrap() + 3;
        let got = n.definition(&doc, Position::new(4, col as u32));
        assert_eq!(got.len(), 1);
        assert!(got[0].path.starts_with("/project-web/"), "{:?}", got[0].path);
    }

    /// The index built in one session is saved by `deactivate` and restored by
    /// the next session's `activate` — but only when the last exit was clean
    /// (the marker written by `deactivate`): a crashed session (no
    /// `deactivate`, hence no fresh marker and the old one already consumed)
    /// starts with an empty index.
    #[test]
    fn persists_the_index_across_sessions() {
        // Session 1: build the index, then exit cleanly.
        let _host = service_setup();
        let mut n = Navigator::default();
        let doc = doc("/project/src/main/java/com/acme/UserService.java", "java", SERVICE);
        assert!(!n.line_markers(&doc).is_empty());
        n.deactivate();

        // Session 2: a clean exit's index is loaded — no search is needed (no
        // on_search handler is registered, so a fresh lookup would return
        // nothing at all), yet navigation still answers.
        let mut n = Navigator::default();
        n.activate(&Context::default()).unwrap();
        let lines: Vec<(u32, String)> = n
            .line_markers(&doc)
            .into_iter()
            .map(|m| (m.line, m.tooltip))
            .collect();
        assert_eq!(lines, [(4, "Go to UserMapper.xml: findById".to_owned()), (8, "Go to UserMapper.xml: insert".to_owned())]);

        // Session 3 simulates a crash: it activated and died before
        // `deactivate` — like the real plugin thread does on a timeout trap.
        let mut crashed = Navigator::default();
        crashed.activate(&Context::default()).unwrap();

        // Session 4: the copy of the last clean write is still trusted (the
        // marker says "the stored copy is complete as of its last write", and
        // every entry is re-proven by reading its XML). A crash costs the
        // unsaved tail, not the whole index.
        let mut n = Navigator::default();
        n.activate(&Context::default()).unwrap();
        assert!(!n.xml_index.is_empty(), "the last clean copy survives a crash");
        let lines: Vec<(u32, String)> = n
            .line_markers(&doc)
            .into_iter()
            .map(|m| (m.line, m.tooltip))
            .collect();
        assert_eq!(lines, [(4, "Go to UserMapper.xml: findById".to_owned()), (8, "Go to UserMapper.xml: insert".to_owned())]);
    }

    /// Switching projects (a file of another root opened) persists the index
    /// too — no IDE exit needed.
    #[test]
    fn persists_the_index_on_a_project_switch() {
        let _host = service_setup();
        let mut n = Navigator::default();
        let doc = doc("/project/src/main/java/com/acme/UserService.java", "java", SERVICE);
        assert!(!n.line_markers(&doc).is_empty());

        // A file of the same project opens: nothing is written yet (no marker).
        n.on_file_opened("/project/src/main/java/com/acme/UserService.java");
        assert!(host::storage::get(CLEAN_KEY).unwrap().is_none());

        // A file of another project opens: the index is saved, marked clean.
        n.on_file_opened("/project-web/src/main/java/Other.java");
        assert_eq!(host::storage::get(CLEAN_KEY).unwrap().as_deref(), Some("1"));

        // A later session trusts the copy.
        let mut n = Navigator::default();
        n.activate(&Context::default()).unwrap();
        assert!(!n.xml_index.is_empty());
    }

    /// Search Everywhere, category `statements`: `ns.id` jumps to the id in
    /// the XML, a bare id finds it in every mapper XML of the project, a
    /// trailing dot lists the namespace's statements, and unknown categories
    /// answer empty.
    #[test]
    fn searches_statements() {
        let _host = setup();
        let mut n = Navigator::default();
        let ctx = _host.invocation();

        // `ns.id` — the statement's id range in the XML.
        let page = n.search("statements", "com.acme.UserMapper.findById", 20, &ctx).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, "com.acme.UserMapper.findById");
        assert_eq!(page.items[0].title, "findById");
        // The row shows the id, then the namespace; the host adds the file name.
        assert_eq!(page.items[0].description.as_deref(), Some("com.acme.UserMapper"));
        let SearchTarget::Location(loc) = &page.items[0].target else { panic!("not a location") };
        assert!(loc.path.ends_with("UserMapper.xml"), "{}", loc.path);
        assert_eq!(loc.range, Range::new(Position::new(2, 14), Position::new(2, 22)));

        // Case-insensitive prefix: `find` lists findById (insert does not).
        let page = n.search("statements", "com.acme.UserMapper.find", 20, &ctx).unwrap();
        assert_eq!(page.items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["findById"]);

        // A trailing dot lists the namespace's statements in file order.
        let page = n.search("statements", "com.acme.UserMapper.", 20, &ctx).unwrap();
        assert_eq!(page.items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["findById", "insert"]);

        // A bare id finds the statement in every mapper XML of the project.
        let page = n.search("statements", "insert", 20, &ctx).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, "com.acme.UserMapper.insert");

        // A namespace alone lists its statements; an id matching nothing
        // answers an empty page; so does a stray leading dot.
        assert!(!n.search("statements", "com.acme.UserMapper", 20, &ctx).unwrap().items.is_empty());
        assert!(n.search("statements", "com.acme.UserMapper.gone", 20, &ctx).unwrap().items.is_empty());
        assert!(n.search("statements", ".find", 20, &ctx).unwrap().items.is_empty());
        assert!(n.search("statements", "", 20, &ctx).unwrap().items.is_empty());

        // Another category is not ours.
        assert!(n.search("routes", "com.acme.UserMapper.findById", 20, &ctx).unwrap().items.is_empty());
    }

    /// A bare-id query walks the project's XML files (cold start: the
    /// navigation index is empty and no mapper was ever navigated), and finds
    /// the statement in every mapper, not only the one already visited — the
    /// two cold-start/coverage regressions the registry review reproduced.
    #[test]
    fn bare_id_search_walks_all_mappers_without_navigation() {
        const ORDER_XML: &str = "<?xml version=\"1.0\"?>\n<mapper namespace=\"com.acme.OrderMapper\">\n  <select id=\"findById\" resultType=\"Order\">\n    select * from orders where id = #{id}\n  </select>\n</mapper>\n";
        let host = MockHost::install();
        host.add_file("pom.xml", "<project/>");
        host.add_file("src/main/resources/mapper/UserMapper.xml", XML);
        host.add_file("src/main/resources/mapper/OrderMapper.xml", ORDER_XML);
        let ctx = host.invocation();

        // Cold start — no navigation at all, no index: both mappers answer.
        let mut n = Navigator::default();
        let page = n.search("statements", "findById", 20, &ctx).unwrap();
        let ids: Vec<&str> = page.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            ["com.acme.OrderMapper.findById", "com.acme.UserMapper.findById"],
            "a cold start must walk the project's mapper XMLs, not read an empty index"
        );
        let SearchTarget::Location(loc) = &page.items[1].target else { panic!("not a location") };
        assert!(loc.path.ends_with("UserMapper.xml"), "{}", loc.path);
        assert_eq!(loc.range, Range::new(Position::new(2, 14), Position::new(2, 22)));

        // After only UserMapper was navigated (its index entry filled), a bare
        // id still finds OrderMapper too — a non-empty index is not the full set.
        let mut n = Navigator::default();
        let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", JAVA);
        assert!(!n.line_markers(&java).is_empty());
        let page = n.search("statements", "findById", 20, &ctx).unwrap();
        assert_eq!(
            page.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["com.acme.OrderMapper.findById", "com.acme.UserMapper.findById"],
            "a partly filled index must not hide the other mappers"
        );
    }

    /// One namespace split over two XMLs (`mapper/` holds the generator's
    /// statements, `mapper/extend/` the hand-written ones — issue #1): the
    /// interface's methods resolve in *both* files, each arrow pointing at the
    /// file that really defines the id, and statement calls to the extend
    /// file's ids jump there too. Before the fix, only one file was kept per
    /// namespace and the other's statements had no arrows.
    #[test]
    fn navigates_a_namespace_split_over_two_xmls() {
        // The generated statements (main file) — a subset of the interface's.
        const MAIN_XML: &str = concat!(
            "<?xml version=\"1.0\"?>\n",                                            // 0
            "<mapper namespace=\"com.acme.UserDeptMapper\">\n",                     // 1
            "  <select id=\"selectByPrimaryKey\" resultType=\"User\">SELECT 1</select>\n", // 2
            "  <insert id=\"insert\">INSERT 1</insert>\n",                          // 3
            "</mapper>\n",                                                          // 4
        );
        // The hand-written statements (extend file, same namespace).
        const EXTEND_XML: &str = concat!(
            "<?xml version=\"1.0\"?>\n",                                            // 0
            "<mapper namespace=\"com.acme.UserDeptMapper\">\n",                     // 1
            "  <select id=\"insertBatch\">INSERT MANY</select>\n",                  // 2
            "  <select id=\"getDeptTreeList\">SELECT TREE</select>\n",              // 3
            "</mapper>\n",                                                          // 4
        );
        const IFACE: &str = concat!(
            "package com.acme;\n\n",
            "public interface UserDeptMapper {\n",
            "    User selectByPrimaryKey(Long id);\n",
            "    int insert(User user);\n",
            "    int insertBatch(@Param(\"list\") java.util.List<User> list);\n",
            "    java.util.List<User> getDeptTreeList(String code);\n",
            "}\n"
        );
        let host = MockHost::install();
        host.add_file("src/main/java/com/acme/UserDeptMapper.java", IFACE);
        host.add_file("src/main/resources/mapper/UserDeptMapper.xml", MAIN_XML);
        host.add_file("src/main/resources/mapper/extend/UserDeptMapper.xml", EXTEND_XML);
        host.add_file("pom.xml", "<project/>");
        let mut n = Navigator::default();

        // Interface → XML: both files' statements get arrows, each pointing
        // into its own file.
        let java = doc("/project/src/main/java/com/acme/UserDeptMapper.java", "java", IFACE);
        let markers: Vec<(u32, String, String)> = n
            .line_markers(&java)
            .into_iter()
            .map(|m| {
                let t = m.target.as_ref().unwrap();
                (m.line, t.path.clone(), m.tooltip)
            })
            .collect();
        assert_eq!(markers.len(), 4, "all four methods have arrows: {markers:?}");
        for (line, path, tooltip) in &markers {
            let want = if *line == 3 || *line == 4 {
                ("src/main/resources/mapper/UserDeptMapper.xml", MAIN_XML)
            } else {
                ("src/main/resources/mapper/extend/UserDeptMapper.xml", EXTEND_XML)
            };
            assert!(path.contains(want.0), "line {line}: {path} not in the right file");
            parse_xml(want.1).statements.iter().find(|s| tooltip.contains(&s.name)).expect("the tooltip names a statement of the file");
        }
        // Precise targets: the extend file's `insertBatch` id.
        let got = n.definition(&java, Position::new(5, 9));
        assert_eq!(got.len(), 1);
        assert!(got[0].path.contains("extend"), "{}", got[0].path);
        assert_eq!(got[0].range, Range::new(Position::new(2, 14), Position::new(2, 25)));

        // A statement call naming the extend file's id jumps there too.
        let service = "package service;\npublic class DeptService {\n    Object save(Object u) { return session.insert(\"com.acme.UserDeptMapper.insertBatch\", u); }\n}\n";
        host.add_file("src/main/java/service/DeptService.java", service);
        let service = doc("/project/src/main/java/service/DeptService.java", "java", service);
        let markers = n.line_markers(&service);
        assert_eq!(markers.len(), 1);
        let target = markers[0].target.as_ref().unwrap();
        assert!(target.path.contains("extend"), "{}", target.path);
        assert_eq!(target.range, Range::new(Position::new(2, 14), Position::new(2, 25)));

        // A cross-file `select="ns.id"` from another mapper's resultMap also
        // resolves (anchor_target searches the whole namespace).
        const NESTED_XML: &str = concat!(
            "<?xml version=\"1.0\"?>\n",                                           // 0
            "<mapper namespace=\"com.acme.OtherMapper\">\n",                        // 1
            "  <resultMap id=\"rm\" type=\"User\">\n",                              // 2
            "    <association property=\"dept\" select=\"com.acme.UserDeptMapper.getDeptTreeList\"/>\n", // 3
            "  </resultMap>\n",                                                     // 4
            "</mapper>\n",                                                          // 5
        );
        host.add_file("src/main/resources/mapper/OtherMapper.xml", NESTED_XML);
        let other = doc("/project/src/main/resources/mapper/OtherMapper.xml", "xml", NESTED_XML);
        let got = n.definition(&other, Position::new(3, 50));
        assert_eq!(got.len(), 1);
        assert!(got[0].path.contains("extend"), "{}", got[0].path);
        assert_eq!(got[0].range, Range::new(Position::new(3, 14), Position::new(3, 29)));

        // Search Everywhere lists the namespace's statements from both files.
        let ctx = host.invocation();
        let page = n.search("statements", "com.acme.UserDeptMapper.", 20, &ctx).unwrap();
        let titles: Vec<&str> = page.items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, ["selectByPrimaryKey", "insert", "insertBatch", "getDeptTreeList"], "both files' statements, file order");
        let SearchTarget::Location(loc) = &page.items[2].target else { panic!("not a location") };
        assert!(loc.path.contains("extend"), "{}", loc.path);
    }

    /// The index keeps *all* of a namespace's files across sessions: a
    /// persisted entry with two paths still answers for both.
    #[test]
    fn persists_a_split_namespace() {
        const MAIN: &str = "<?xml version=\"1.0\"?>\n<mapper namespace=\"com.acme.UserMapper\">\n  <select id=\"findById\">SELECT 1</select>\n</mapper>\n";
        const EXTEND: &str = "<?xml version=\"1.0\"?>\n<mapper namespace=\"com.acme.UserMapper\">\n  <select id=\"insertBatch\">INSERT MANY</select>\n</mapper>\n";
        let _host = MockHost::install();
        let host_files = [
            ("src/main/resources/mapper/UserMapper.xml", MAIN),
            ("src/main/resources/mapper/extend/UserMapper.xml", EXTEND),
        ];
        // One search handler answering both files for the namespace query.
        let host = _host;
        host.add_file("pom.xml", "<project/>");
        host.add_file("src/main/java/com/acme/UserMapper.java", "package com.acme;\npublic interface UserMapper {\n    void findById(Long id);\n    void insertBatch(java.util.List<Long> ids);\n}\n");
        for (path, text) in host_files {
            host.add_file(path, text);
        }
        host.on_search(move |query, _| {
            let namespace = query.pattern.split(r#"["']"#).nth(1).unwrap_or_default().replace('\\', "");
            let mut matches = Vec::new();
            for (path, text) in host_files {
                if let Some(line) = text.lines().position(|l| l.contains(&format!("namespace=\"{namespace}\""))) {
                    matches.push(TextMatch {
                        location: Location {
                            path: format!("/project/{path}"),
                            range: Range::new(Position::new(line as u32, 0), Position::new(line as u32, 0)),
                        },
                        line: String::new(),
                    });
                }
            }
            Ok(TextSearch { matches, limit_hit: false })
        });
        let mut n = Navigator::default();
        let java = doc(
            "/project/src/main/java/com/acme/UserMapper.java",
            "java",
            "package com.acme;\npublic interface UserMapper {\n    void findById(Long id);\n    void insertBatch(java.util.List<Long> ids);\n}\n",
        );
        assert_eq!(n.line_markers(&java).len(), 2, "both files' statements resolve");
        n.deactivate();

        // The next session loads the index (both paths) and still answers.
        let mut n = Navigator::default();
        n.activate(&Context::default()).unwrap();
        assert_eq!(n.line_markers(&java).len(), 2, "the persisted entry holds both files");
    }

}
