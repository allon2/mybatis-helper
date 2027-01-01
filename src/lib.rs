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

use openidea_plugin::file_actions::{FileAction, FileActions, FileOperation};
use openidea_plugin::indexing::{Anchor as IndexAnchor, Document as IndexedDocument, DocumentIndexer, Edges};
use openidea_plugin::language_features::LanguageFeatures;
use openidea_plugin::providers::{CompletionItem, CompletionKind, Document, LineMarker, Providers};
use openidea_plugin::search::{SearchItem, SearchPage, SearchProvider, SearchTarget};
use openidea_plugin::text::{offset, position};
use openidea_plugin::{
    Context, Error, Event, EventKind, Invocation, Location, LogLevel, NotificationLevel, Plugin, Position, Project,
    Range, TextEdit, TextQuery, host, register_plugin,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

mod kotlin;

/// How long a namespace without an XML file is not looked up again.
const INDEX_TTL: Duration = Duration::from_secs(30);
/// How long a *proven* miss (the file-name glob had candidates, none declared
/// the namespace; the search answered `Ok` with no matches) is not looked up
/// again. Shorter than [`INDEX_TTL`]: a miss is much more often "not indexed
/// yet" than "not there" — right after an IDE start the host's file index is
/// still building, and a namespace cached as missing then would suppress the
/// arrows of every file opened in the next half minute (issue #7's "the Java
/// side has no arrows until the XML was opened once"). A lookup whose answer
/// was *uncertain* (a failed or cancelled search) is not cached at all.
const MISS_TTL: Duration = Duration::from_secs(8);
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

/// The runtime types a service's everyday locals and fields are declared as:
/// collections, primitives' boxes, strings, dates and friends. A typed call
/// site on one (`map.get(k)`, `list.add(x)`, `user.getName()` on a
/// `LoginUser`…) can only be a same-file method or another library's API —
/// never a mapper interface's statement — so the background index publishes
/// nothing for it: its `tstmt:` key would be defined by nobody, and the dead
/// anchors pushed whole projects past the host's association budget (see
/// [`Navigator::index_call_sites`]). Not exhaustive — an arbitrary POJO still
/// publishes — but these cover the bulk of the volume. Kept in sync with the
/// shapes `java_declarations` pairs; a same-named project type (`com.acme.Map`
/// with methods) is a mapper the way the graph sees it either way, and its
/// XML defines the key — publishing is then correct, and this list would
/// wrongly hide it; a class named like one of these is rare past reason.
const RUNTIME_TYPES: [&str; 40] = [
    "Object", "String", "StringBuilder", "StringBuffer", "CharSequence", "Character", "Boolean", "Byte", "Short",
    "Integer", "Long", "Float", "Double", "Number", "Math", "Class", "System", "Thread", "Runnable", "Exception",
    "RuntimeException", "Throwable", "Error", "Iterable", "Comparable", "Optional", "Stream", "Date", "Calendar",
    "BigDecimal", "BigInteger", "Collection", "List", "Set", "Map", "Queue", "Deque", "Iterator", "Entry", "Arrays",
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

/// The index-key prefix of the XML-only statement definition a method's
/// gutter arrow resolves: `xstmt:{Namespace}.{id}` is defined by the mapper
/// XML alone, while the `stmt:` key is defined by the XML *and* every
/// same-named interface method. A method's arrow spells `xstmt:`, so its
/// targets are statements only — overloaded methods share their name and
/// with it the `stmt:` key, and would otherwise become each other's only
/// targets when no XML defines the id (an interface that is no mapper drew
/// arrows onto its own overloads). The XML side publishes no marker under
/// this key: the statement's own arrow is the `stmt:` one, whose targets
/// are the methods.
const XML_STMT_PREFIX: &str = "xstmt:";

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
    /// `#{…}` / `${…}` placeholders in the bodies of the file's statements:
    /// one entry per match (the whole `#{…}`, closing brace included). A
    /// dotted value (`#{user.name}`) resolves by segments — the first to the
    /// method's `@Param`/parameter, the rest toward the parameter type's
    /// fields (the interactive path walks them; the index publishes the
    /// whole placeholder under the first segment's `prop:` key).
    pub sql_param_refs: Vec<Named>,
    /// The enclosing statement's parameter type for each entry of
    /// `sql_param_refs` — parallel lengths; `None` when the statement named
    /// no type (`parameterType` absent and no enclosing resultMap).
    pub sql_param_owners: Vec<Option<String>>,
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
            // The statement's body holds the `#{…}` / `${…}` placeholders: from
            // the opening tag's `>` to its closing `</name>`. A nested tag
            // (`<if test>…</if>`, `<where>`, a CDATA section) stays inside the
            // span — dynamic SQL is part of the statement, and its placeholders
            // bind to the same parameters. Each placeholder's owner is the
            // statement's parameter type (the `parameterType`/`resultMap`-fed
            // `owner`), so a dotted value's segments resolve against it.
            //
            // `tag_end` is the absolute position of the tag's `>` (or of the
            // next `<` when the tag never closes): the body begins at
            // `tag_end + 1`, but only when the tag really ended — a scan
            // across an unclosed tag would run into a later statement's
            // placeholders.
            if tag_end < text.len() && text.as_bytes()[tag_end] == b'>' {
                let body_start = tag_end + 1;
                if let Some(open) = text[body_start..].find(&format!("</{name}>")) {
                    let body = &text[body_start..body_start + open];
                    // The body's placeholders bind to the statement's *own*
                    // `parameterType` — never the ambient owner (a previous
                    // statement's type or the enclosing resultMap's): an
                    // insert with no parameterType takes its values from the
                    // interface method's parameters, and publishing the stale
                    // type's keys would only add dead anchors.
                    let body_owner = named("parameterType").map(|t| t.name);
                    for (value, ps, pe) in sql_params(body) {
                        out.sql_param_refs.push(Named {
                            name: value,
                            range: positions.range(body_start + ps, body_start + pe),
                        });
                        out.sql_param_owners.push(body_owner.clone());
                    }
                }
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

/// The index just past the string, char literal or text block opening at
/// `bytes[i]`. A text block (Java `"""…"""`, the same shape as a Kotlin raw
/// string) runs to its closing `"""` — its content is data, not code, and
/// must never reach the scanners (full-width punctuation in one used to
/// stall `class_members_of` to death, and its `name =` shapes made false
/// members). An unterminated block runs to the end of the text: a block
/// spans lines by definition, so no newline resync exists — a half-typed
/// block hides the rest of the file until its closing `"""` is written, as
/// it does for the compiler.
fn skip_string(bytes: &[u8], mut i: usize) -> usize {
    if bytes[i] == b'"' && bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"') {
        i += 3;
        while i < bytes.len() {
            match bytes[i] {
                // Escapes lex as in a string literal: `\"""` (an escaped quote
                // plus two raw ones) is content — javac's way to hold `"""` —
                // not a closing delimiter.
                b'\\' => i += 2,
                b'"' if bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"') => return i + 3,
                _ => i += 1,
            }
        }
        return bytes.len();
    }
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
/// with offsets in `args` (quotes excluded). A text block (`"""…"""`) counts
/// as one literal — the quotes skipped are its six delimiter chars. Unterminated
/// strings are skipped.
fn string_literals(args: &str) -> Vec<(String, usize, usize)> {
    let bytes = args.as_bytes();
    let mut out = Vec::new();
    let mut s = 0;
    while s < bytes.len() {
        if bytes[s] == b'"' {
            let e = skip_string(bytes, s);
            if e > s + 1 && bytes[e - 1] == b'"' {
                if bytes.get(s + 1) == Some(&b'"') && bytes.get(s + 2) == Some(&b'"') {
                    // A text block: strip the `"""` on each side.
                    out.push((args[s + 3..e - 3].to_owned(), s + 3, e - 3));
                } else {
                    out.push((args[s + 1..e - 1].to_owned(), s + 1, e - 1));
                }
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
                                // A text block's delimiters are stripped
                                // like a plain quote (an id may sit in one).
                                let (vs, ve) = if bytes.get(k + 1) == Some(&b'"') && bytes.get(k + 2) == Some(&b'"') {
                                    (k + 3, e - 3)
                                } else {
                                    (k + 1, e - 1)
                                };
                                return Some((args[vs..ve].to_owned(), vs, ve));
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
    class_members_of(text, &decl)
}

/// The members of the type whose declaration `decl` is (one of
/// [`type_declarations`]' output): the body-walk half of [`class_members`],
/// split out so a caller that already holds every declaration —
/// `index_java`, which publishes each type's members — scans the text once
/// instead of once per type (a generated Example class holding inner types
/// re-ran the whole-text declaration scan per inner type).
fn class_members_of(text: &str, decl: &Named) -> Vec<Named> {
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
            // The ident run is scanned per whole char (a legal non-ASCII
            // field name — `int 计数;` — is a member like any other), so the
            // entry test must decide on the whole char too, not on the byte:
            // a multi-byte char's first byte cast to char may itself read
            // alphanumeric (`。` = E3 80 82 → `ã`), and an arm entered on the
            // byte whose run scan then finds nothing (the char `。` is
            // punctuation) steps nowhere — an infinite loop that burned the
            // whole CPU budget (the 0.7.5 crash, issue #6). Entry and run
            // scan share the char predicate, so a run is never empty and the
            // cursor always advances; the default arm steps whole chars.
            _ if text[i..].chars().next().is_some_and(ident) => {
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
                                    // A text block's delimiters (`"""` each
                                    // side) are stripped like a plain quote,
                                    // and the block's incidental indentation
                                    // trimmed off the key (a block spans
                                    // lines; the statement id is one of them).
                                    let (vs, ve) = if bytes.get(k + 1) == Some(&b'"') && bytes.get(k + 2) == Some(&b'"')
                                    {
                                        let (vs, ve) = (k + 3, e - 3);
                                        let content = &text[vs..ve];
                                        let lead = content.len() - content.trim_start().len();
                                        let trail = content.len() - content.trim_end().len();
                                        (vs + lead, ve - trail)
                                    } else {
                                        (k + 1, e - 1)
                                    };
                                    let value = &text[vs..ve];
                                    if value.contains('.') && !value.ends_with('.') {
                                        out.push(CallRef { statement: (value.to_owned(), vs, ve) });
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
    // The sites' line/column positions from one forward-walking `Positions`:
    // sites are met in byte order, so each query only reads the gap since the
    // last one. (The SDK's `position()` re-reads the text from the start on
    // every call — per site that is quadratic, and a large service file burned
    // its whole 5-billion-fuel call budget on it.)
    let mut positions = Positions::new(text);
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
                            let range = Range::new(positions.of(i), positions.of(j));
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
    // Positions come from one forward-walking `Positions` (the SDK's
    // `position()` re-reads the text from the start per call — quadratic on a
    // file with many braces/declarations, and background indexing runs this on
    // every Java file).
    let mut positions = Positions::new(text);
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
    // Per open block, the `out` indexes of the declarations scoped to it whose
    // close line is still open — the `}` arm back-fills exactly these, so a
    // file with many declarations costs one pass overall.
    let mut open_blocks: Vec<Vec<usize>> = Vec::new();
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
                        let mut d = Declared::new(word, type_name, positions.of(i));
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
                            // The close is back-filled when the block closes:
                            // this list is the block's, so the `}` arm scans
                            // the block's own declarations only (it used to
                            // sweep all of `out` per `}` — quadratic).
                            open_blocks.last_mut().unwrap().push(out.len());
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
                let open = positions.of(i);
                // The parameter list's body brace: every declaration awaiting
                // one takes this block as its scope (several parameters share
                // it — the list's `,`s each join the same wait).
                open_blocks.push(Vec::new());
                for idx in await_bodies.drain(..) {
                    // The block's close is unknown yet; the matching `}` arm
                    // back-fills the block's own declarations by their open
                    // line.
                    out[idx] = out[idx].clone().in_block(open, Position::new(u32::MAX, 0));
                    open_blocks.last_mut().unwrap().push(idx);
                }
                depth += 1;
                opens.push(open);
                prev = None;
                i += 1;
            }
            b'}' => {
                // Back-fill: the declarations scoped to *this* block (opened at
                // depth `depth`) learn their close line — the block's own
                // list, not a sweep of every declaration ever collected.
                if let Some(closed) = open_blocks.pop()
                    && let Some(&open) = opens.last()
                {
                    let close = positions.of(i);
                    for idx in closed {
                        if let Some((o, e)) = out[idx].block
                            && o == open.line
                            && e == u32::MAX
                        {
                            out[idx].block = Some((o, close.line));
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
    // Positions from one forward-walking `Positions` (see `java_declarations`):
    // the SDK's `position()` re-reads the text from the start per call.
    let mut positions = Positions::new(text);
    let mut i = 0;
    // Open blocks, by the line each opened on; a declaration inside any block
    // is scoped to it. Kotlin's constructor parameters
    // (`class S(private val userMapper: UserMapper)`) sit inside the class's
    // braces in the common shape, so the enclosing block is the class body —
    // the parameter's visibility then matches the property it doubles as.
    let mut opens: Vec<Position> = Vec::new();
    // Per open block, the `out` indexes of its still-open declarations — the
    // `}` arm back-fills only these (never a sweep of all of `out`).
    let mut open_blocks: Vec<Vec<usize>> = Vec::new();
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'/' if matches!(bytes.get(i + 1), Some(b'/' | b'*')) => i = skip_comment(bytes, i),
            b'{' => {
                opens.push(positions.of(i));
                open_blocks.push(Vec::new());
                i += 1;
            }
            b'}' => {
                if let (Some(closed), Some(&open)) = (open_blocks.pop(), opens.last()) {
                    let close = positions.of(i);
                    for idx in closed {
                        if let Some((o, e)) = out[idx].block
                            && o == open.line
                            && e == u32::MAX
                        {
                            out[idx].block = Some((o, close.line));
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
                        let mut d = Declared::new(name, &type_name, positions.of(i));
                        // Inside any block the scope is that block; at the
                        // file's top level (no block open) it is the file.
                        if let Some(&open) = opens.last() {
                            d = d.in_block(open, Position::new(u32::MAX, 0));
                            open_blocks.last_mut().unwrap().push(out.len());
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
/// so the list's-first fallback only answers scans of broken or generated
/// fragments, where any match beats none. Two methods' same-named parameters
/// thus resolve independently — the first method's call never claims the
/// second's type, and a parameter stops shadowing a field when its method
/// ends. The list holds one name's declarations in source order (see
/// [`DeclarationsByName`]), so the fallback is the list's first.
fn visible_declaration<'d>(decls: &[&'d Declared], name: &str, at: Position) -> Option<&'d Declared> {
    let visible = |d: &&&Declared| {
        d.name == name && d.at <= at && d.block.is_none_or(|(_, close)| at.line <= close)
    };
    decls.iter().rev().find(visible).copied().or_else(|| decls.first().copied())
}

/// The declarations of one file grouped by name: [`visible_declaration`] per
/// call site scans *every* declaration otherwise, and a generated service
/// (a hundred locals named `map` over a hundred call sites) pays a
/// declarations × sites sweep. The per-name lists keep source order, so the
/// same last-before-call rule answers from the (short) same-name list.
#[derive(Default)]
struct DeclarationsByName<'d> {
    by_name: BTreeMap<&'d str, Vec<&'d Declared>>,
}

impl<'d> DeclarationsByName<'d> {
    fn new(decls: &'d [Declared]) -> Self {
        let mut by_name: BTreeMap<&'d str, Vec<&'d Declared>> = BTreeMap::new();
        for d in decls {
            by_name.entry(d.name.as_str()).or_default().push(d);
        }
        DeclarationsByName { by_name }
    }

    /// [`visible_declaration`] over the name's own list only.
    fn visible(&self, name: &str, at: Position) -> Option<&'d Declared> {
        let list = self.by_name.get(name)?;
        visible_declaration(list, name, at)
    }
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

/// One namespace's XMLs as looked up: `(path, parse)` pairs. Shared behind an
/// `Rc` (a namespace may hold several files, each hundreds of owned strings)
/// so the statement-call and call-site paths, which answer the same lookup per
/// call site, search the one parsed copy by reference instead of cloning it
/// per site.
type Xmls = Vec<(String, Rc<MapperXml>)>;

/// A parsed mapper XML and the fingerprint of the text it was parsed from:
/// the file is re-parsed only when its text changed (an edited file), so a
/// file calling a mapper many times parses it once. The parse sits behind an
/// `Rc`: a `read_cached` hit used to clone the whole `MapperXml` — hundreds
/// of owned strings — on every answer.
#[derive(Clone, Debug)]
struct CachedXml {
    /// The text's length and hash.
    fingerprint: (usize, u64),
    xml: Rc<MapperXml>,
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
    /// Java types looked up for the file being linked, name → where it
    /// resolved (or that it did not): one fresh lookup per distinct name per
    /// editor call, the repeats answered from here. A mapper XML repeats a
    /// type across its statements (`resultType=`/`parameterType=` of the same
    /// PO a dozen times), and a fresh lookup is a project glob plus a whole
    /// file read — the repeats used to re-run it per mention. Capped at
    /// [`MAX_TYPES`] fresh entries (misses included: they are the expensive
    /// ones, a whole-project search); cleared where the editor call starts.
    type_cache: BTreeMap<String, Option<(String, Range)>>,
    /// Java classes whose members were read for the file being linked, with
    /// their file and member lists: one file read serves all the properties
    /// of one resultMap (`<id>` + a dozen `<result>`s), and the map is
    /// dropped when the next editor call starts. The lists sit behind an
    /// `Rc` (a generated PO's hundred members are shared, never cloned per
    /// property — see [`Navigator::member_for`]).
    members: BTreeMap<String, (String, Rc<Vec<Named>>)>,
    /// The user's call methods (the `callMethods` setting), `None` until the
    /// first read; `load_call_methods` fills it, `handle_events` clears it.
    call_methods: Option<Vec<String>>,
    /// The user's receiver classes (the `callClasses` setting), `None` until
    /// the first read; `load_call_methods` fills it, `handle_events` clears it.
    call_classes: Option<Vec<String>>,
    /// Where Ctrl+Click goes from a Java/Kotlin mapper method or typed call
    /// (the `definitionTarget` setting): `true` = the XML statement (the
    /// default), `false` = the mapper method's own declaration. `None` until
    /// the first read; `handle_events` clears it like the other caches.
    definition_target_xml: Option<bool>,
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

    /// Records the mapper XML just linked (`links`'s xml branch parsed its
    /// namespace): a proven hit under the file's own project root, before any
    /// lookup of it has succeeded there. Opening the XML is how the user
    /// fixes a Java side left without arrows by an early miss (issue #7) —
    /// recording it makes the fix immediate *and* durable (`save_index`
    /// keeps positive entries for the next session). Existing positive
    /// entries are merged (a namespace split over `mapper/` +
    /// `mapper/extend/` keeps all of its files), negative ones replaced.
    fn remember_xml(&mut self, path: &str, namespace: &str) {
        let Some(project) = project_of(path) else { return };
        let Ok(root) = project.root() else { return };
        if !namespace.chars().all(|c| ident(c) || c == '.') {
            return;
        }
        let index = self.xml_index.entry(root.clone()).or_default();
        if index.len() >= MAX_INDEXED {
            index.retain(|_, (at, paths)| paths.is_some() || at.elapsed() < INDEX_TTL);
        }
        let now = Instant::now();
        let paths = index.entry(namespace.to_owned()).or_insert((now, Some(Vec::new()))).1.get_or_insert_with(Vec::new);
        if !paths.iter().any(|p| p == path) {
            paths.push(path.to_owned());
        }
        // The editors showing the Java side may still display the empty answer
        // an earlier lookup gave them (issue #7): ask the host to call our
        // line-markers provider again (API 1.24, debounced; older hosts
        // refuse the call and keep the current behavior). Opening the XML
        // fixes the Java tab in place, without an edit or a tab switch.
        //
        // The refresh carries no path: the frontend re-asks only the editor
        // showing `path` when one is given (`lineMarkerGutter.ts` drops the
        // event unless `event.path === ctx.path`), and the tabs that hold the
        // stale answer show the *interface*, not this XML. `None` reaches
        // every editor of the plugin's declared languages, gated by language
        // (`java`/`kotlin`/`xml`) and root — the XML tab re-asks too, which
        // costs one provider call and changes nothing.
        let _ = project.refresh_line_markers(None);
    }

    /// A mapper XML was created, edited or removed: the negative entries of
    /// its project may be stale now (a namespace cached as missing may exist,
    /// or the removed file was the last one caching claimed was missing
    /// because the read raced the removal). Drop them all — they are few, and
    /// a dropped one only costs its next lookup a fresh try. Positive entries
    /// stay: they are re-proven by reading the XML on every use.
    fn drop_stale_misses(&mut self, path: &str) {
        if !path.rsplit(['/', '\\']).next().unwrap_or(path).ends_with(".xml") {
            return;
        }
        let Some(project) = project_of(path) else { return };
        let Ok(root) = project.root() else { return };
        if let Some(entries) = self.xml_index.get_mut(&root) {
            entries.retain(|_, (_, paths)| paths.is_some());
        }
        // The XML just created may be the namespace a Java side was told was
        // missing: the cached misses are gone, and the editors still showing
        // no arrows re-ask through `refresh_line_markers` (older hosts refuse
        // the call and wait for the next edit or tab switch, as before).
        // `None`, not the XML's path: the stale answer sits in the editors
        // showing Java/Kotlin interfaces, and a path-scoped refresh reaches
        // only the editor of that exact file (`lineMarkerGutter.ts` matches
        // `event.path` against `ctx.path`). The graph side needs no refresh —
        // the changed file re-enters the navigation batches on its own and a
        // finished batch settles the graph markers by itself.
        let _ = project.refresh_line_markers(None);
    }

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
    fn xml_for(&mut self, project: &Project, namespace: &str) -> Xmls {
        self.xml_for_bounded(project, namespace, false)
    }

    /// The parsed contents of the XML at `path`, read through `project`.
    /// The text is always read (so an edited or unsaved file is never served
    /// stale), but it is parsed only when it changed since the last read:
    /// parsing a mapper XML costs milliseconds, and a class calling one
    /// mapper dozens of times would spend the editor call's whole budget on
    /// it (the IDE then drops every marker of the file). The parse is shared
    /// ([`Rc`]): a hit used to clone the whole `MapperXml` per answer, and
    /// the statement-call path answers per call site.
    ///
    /// The cache is a separate argument, not `self`, so a caller may hold the
    /// background task's handle while reading.
    fn read_cached(cache: &mut BTreeMap<String, CachedXml>, project: &Project, path: &str) -> Option<Rc<MapperXml>> {
        let text = project.read_file(path).ok()?;
        let fingerprint = fingerprint(&text);
        let xml = match cache.get(path) {
            Some(cached) if cached.fingerprint == fingerprint => Rc::clone(&cached.xml),
            _ => {
                let xml = Rc::new(parse_xml(&text));
                if cache.len() >= MAX_PARSED {
                    // A long session in many projects: drop the lot rather
                    // than grow without bound (the next read parses again).
                    cache.clear();
                }
                cache.insert(path.to_owned(), CachedXml { fingerprint, xml: Rc::clone(&xml) });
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
    fn xml_for_bounded(&mut self, project: &Project, namespace: &str, budgeted: bool) -> Xmls {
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
                let mut hits: Xmls = Vec::new();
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
            Some((age, None)) if age < MISS_TTL => {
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
        let mut hit: Xmls = Vec::new();
        let proven = |path: &str, hit: &mut Xmls, parsed: &mut BTreeMap<String, CachedXml>| {
            if let Some(xml) = Self::read_cached(parsed, project, path)
                && Self::declares(&xml, namespace)
            {
                hit.push((path.to_owned(), xml));
            }
        };
        for path in &named {
            proven(path, &mut hit, &mut self.parsed);
        }
        // The namespace search failing (the host's index not ready yet, say)
        // or being cancelled leaves the answer *uncertain*: an `Ok` with no
        // matches proves the namespace is nowhere, an error proves nothing.
        // Only a proven miss is cached — and briefly (see MISS_TTL) — so the
        // next editor call retries an uncertain one instead of swallowing it.
        let mut proven_miss = true;
        if hit.is_empty() && !self.sweep_cancelled() {
            match project.search_text(&namespace_query(namespace), MAX_MAPPERS) {
                Ok(found) => {
                    let mut paths: Vec<&str> = found.matches.iter().map(|m| m.location.path.as_str()).collect();
                    paths.dedup();
                    for path in &paths {
                        proven(path, &mut hit, &mut self.parsed);
                    }
                }
                Err(e) => {
                    proven_miss = false;
                    // Info: the search could not run — this miss proves
                    // nothing, and it is the line that tells a broken host
                    // index (issue #7's "index not ready") apart from a
                    // namespace that is really nowhere.
                    host::log(LogLevel::Info, &format!("namespace search failed, will retry: {namespace}: {e}"));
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
        if hit.is_empty() && self.sweep_cancelled() {
            // The user stopped the sweep: the answer is again uncertain, and
            // the other roots left untried must not read as "nowhere".
            proven_miss = false;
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
        if hit.is_empty() {
            if proven_miss {
                // Info, not debug: the IDE's log file keeps info and above, and
                // a "no arrows" report is diagnosed from exactly this line —
                // issue #7's first two rounds lost a day to it being invisible
                // by default. The proven/uncertain distinction (a proven miss
                // says the whole project was searched and the namespace is
                // nowhere; the pair of misses below says the search could not
                // run) survives in the wording.
                host::log(LogLevel::Info, &format!("no mapper XML for {namespace} (proven miss, cached {MISS_TTL:?})"));
                index.insert(namespace.to_owned(), (Instant::now(), None));
            } else {
                // Uncertain: cache nothing, so the next call retries at once.
                index.remove(namespace);
            }
        } else {
            let paths: Vec<String> = hit.iter().map(|(path, _)| path.clone()).collect();
            host::log(LogLevel::Info, &format!("namespace {namespace} -> {} file(s)", paths.len()));
            index.insert(namespace.to_owned(), (Instant::now(), Some(paths)));
        }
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
    ) -> Xmls {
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
        let mut answer: Xmls = Vec::new();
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
            let mut hits: Xmls = Vec::new();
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
            if let Some(hit) = pick(xml, doc.path.clone()) {
                return Some(hit);
            }
            // A bare id missing from this file: the namespace may be split
            // over several XMLs (the generator's `mapper/Foo.xml` plus a
            // hand-written `mapper/extend/Foo.xml` — the generator's
            // `Base_Column_List` `<sql>` lives in the base one, the includes
            // in the extension), so look into the namespace's other files
            // before giving up. The index's entry usually holds only the
            // file that opened or answered last (`remember_xml` records one
            // file at a time), so the cached answer would miss the fragment
            // forever: drop the entry and look up afresh — the fresh lookup
            // discovers every file of the namespace and is written back.
            if let Ok(root) = project.root()
                && let Some(index) = self.xml_index.get_mut(&root)
            {
                index.remove(here_ns);
            }
            return self
                .xml_for(project, here_ns)
                .into_iter()
                .filter(|(path, _)| *path != doc.path)
                .find_map(|(path, other)| pick(&other, path));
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
    /// packages may hold a `User`). Each distinct name is looked up once per
    /// editor call (`type_cache`), the repeats answered from there — the same
    /// PO named a dozen times in one XML globbed once, not per mention.
    /// Capped at [`MAX_TYPES`] entries (misses included: they cost the most —
    /// a whole-project search — and a type stays absent for the whole call).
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
        // The repeats of this editor call: answered without a glob. The cache
        // holds misses too (`None`) — they cost the most and stay absent.
        if self.type_cache.len() >= MAX_TYPES {
            self.type_cache.clear();
        }
        if let Some(hit) = self.type_cache.get(name) {
            return hit.clone();
        }
        let simple = name.rsplit('.').next().unwrap_or(name);
        let verify = |text: &str, path: &str| -> Option<(String, Range)> {
            let decl = type_declaration(text, simple)?;
            Some((path.to_owned(), decl))
        };
        let mut paths = Vec::new();
        if name.contains('.') {
            let rel = format!("**/{}.java", name.replace('.', "/"));
            paths.extend(project.find_files(&rel, 1).unwrap_or_default());
        }
        if paths.is_empty() {
            // A bare name, or an FQN whose file is not where the package says:
            // search the project for files named like the class.
            paths.extend(project.find_files(&format!("**/{simple}.java"), MAX_MAPPERS).unwrap_or_default());
        }
        // Read each candidate until one really declares the type (a bare name
        // may match several unrelated classes; the first to declare it wins).
        let mut found = None;
        for path in paths {
            if let Ok(text) = project.read_file(&path)
                && let Some(decl) = verify(&text, &path)
            {
                found = Some(decl);
                break;
            }
        }
        self.type_cache.insert(name.to_owned(), found.clone());
        found
    }

    /// Where the property `name` of the Java type `owner` is declared: its
    /// field or getter in the type's file (see [`type_for`] for how the file
    /// is found). The members of one class are read once per editor call
    /// (`members`), so a resultMap with a dozen properties reads its class
    /// once. The lists live behind an `Rc` and are searched in place: a
    /// generated PO class holds a hundred members, and cloning the list per
    /// property (a hundred clones of a hundred owned strings for one
    /// resultMap) used to be the editor call's whole budget.
    fn member_for(&mut self, project: &Project, owner: &str, name: &str) -> Option<Location> {
        let cached = self.members.get(owner).cloned();
        let (path, members) = match cached {
            Some(hit) => hit,
            None => {
                if self.members.len() >= MAX_TYPES {
                    return None;
                }
                let (path, _) = self.type_for(project, owner)?;
                let text = project.read_file(&path).ok()?;
                let members = Rc::new(class_members(&text, owner.rsplit('.').next().unwrap_or(owner)));
                let hit = (path.clone(), Rc::clone(&members));
                self.members.insert(owner.to_owned(), hit);
                (path, members)
            }
        };
        let hit = members.iter().find(|m| m.name == name)?;
        Some(Location { path, range: hit.range })
    }

    /// Where one `#{…}` / `${…}` placeholder of a mapper XML jumps: a bare
    /// value (`#{id}`) to the mapper method's `@Param("id")`/parameter — a
    /// property of the statement's `parameterType` when no parameter carries
    /// the name (the single-PO shape); a dotted value's *last* segment
    /// (`#{user.name}` → `name`) to a property of the first segment's type —
    /// the parameter `user`'s declared class, its `@Param` annotation
    /// carrying the SQL name. The first segment keeps its own jump (it is
    /// the `@Param`/parameter, resolved by the bare-value arm when a
    /// placeholder names it alone). `owner` is the statement's parameter
    /// type, when the XML named one; `mapper` is the interface's parse and
    /// `mapper_text` its file's text (one read per file, shared by every
    /// placeholder).
    fn sql_param_link(
        &mut self,
        project: &Project,
        mapper_path: &str,
        mapper_text: &str,
        mapper: &MapperInterface,
        occ: &Named,
        owner: Option<&str>,
    ) -> Option<(Named, Location, String)> {
        if !occ.name.contains('.') {
            // A bare value: the parameter whose SQL name is the value.
            for (m, params) in &mapper.methods {
                if let Some(p) = params.iter().find(|p| p.name == occ.name) {
                    return Some((
                        occ.clone(),
                        Location { path: mapper_path.to_owned(), range: p.range },
                        format!("{}({})", m.name, p.name),
                    ));
                }
            }
            // No parameter carries it: a property of the statement's
            // parameter type (`parameterType="User"`, `#{id}` = the PO's field).
            let owner = owner?;
            let target = self.member_for(project, owner, &occ.name)?;
            return Some((occ.clone(), target, format!("{owner}.{}", occ.name)));
        }
        // A dotted path: the first segment names the parameter (or, when
        // nothing does, the owner type is the value's class — a statement may
        // write `#{user.name}` where `user` is a property of the
        // `parameterType`), the last one a property of its class. Exactly two
        // segments: a longer path (`#{user.dept.name}`) would need the
        // *member's* type to walk the middle segment — skipped rather than
        // resolved against the wrong type (a `name` on the parameter class
        // that belongs to a nested `dept` would jump wrong).
        if occ.name.matches('.').count() != 1 {
            return None;
        }
        let first = occ.name.split('.').next().unwrap_or_default();
        let last = occ.name.rsplit('.').next().unwrap_or_default();
        let ty = self
            .param_type(mapper, mapper_text, first)
            .or_else(|| owner.and_then(|o| self.member_for(project, o, first).map(|_| o.to_owned())))
            .or_else(|| owner.map(str::to_owned))?;
        // `type_for` resolves the class (cache-served; a miss is one glob),
        // `member_for` the property inside it. The simple name is what a
        // dotted/generic type still answers through (the FQN's tail).
        let simple = ty.rsplit(['.', '<', '>', '?', ',']).find(|s| !s.is_empty()).unwrap_or(&ty).to_owned();
        let target = self.member_for(project, &simple, last)?;
        // The link sits on the last segment's own characters: everything
        // before the final dot is dropped from the placeholder's range.
        let col = occ.range.start.character + utf16_len(&occ.name[..occ.name.len() - last.len()]);
        let link = Named {
            name: last.to_owned(),
            range: Range::new(Position::new(occ.range.start.line, col), Position::new(occ.range.start.line, col + utf16_len(last))),
        };
        Some((link, target, format!("{simple}.{last}")))
    }

    /// The declared type of the parameter whose SQL name is `name` (the
    /// `@Param` value, or the bare parameter name): the parameter's range in
    /// the mapper's text, the type read around it. `@Param("user") User user`
    /// → `User`; a bare `User user` whose SQL name is `user` → `User`.
    /// `mapper_text` is the interface file's text, read by the caller (one
    /// read per file, every placeholder of it shared).
    fn param_type(&self, mapper: &MapperInterface, mapper_text: &str, name: &str) -> Option<String> {
        for (_, params) in &mapper.methods {
            if let Some(p) = params.iter().find(|p| p.name == name) {
                return param_type_at(mapper_text, p.range.start);
            }
        }
        None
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
            // The file just proved it maps `ns.name`: record it, so a Java
            // side that missed this namespace earlier (a startup-window miss
            // is cached) resolves right away, without a fresh lookup.
            self.remember_xml(&doc.path, &ns.name);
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
            // class. Each *distinct* name is a fresh lookup (a project search,
            // see `type_for`), so a mapper naming many unknown types resolves
            // the first few; repeats of one name answer from the cache.
            self.type_cache.clear();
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
            // `#{…}` / `${…}` in the statements' bodies: a bare value to the
            // method's `@Param`/parameter, a dotted value's last segment to
            // the parameter type's property. The interface is read and parsed
            // once for the whole file (the parse serves every placeholder); a
            // mapper interface in Kotlin parses to no Java methods and its
            // own parse is kept (its params link the same way).
            if let Some((mapper_path, mapper)) = self.interface_for(&project, &ns.name) {
                let mapper_text = project.read_file(&mapper_path).unwrap_or_default();
                let parsed = parse_java(&mapper_text);
                let mapper = if parsed.methods.is_empty() { mapper } else { parsed };
                for (occ, owner) in xml.sql_param_refs.iter().zip(&xml.sql_param_owners) {
                    let Some(link) = self.sql_param_link(&project, &mapper_path, &mapper_text, &mapper, occ, owner.as_deref()) else {
                        continue;
                    };
                    out.push(link);
                }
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

    /// The XML-statement links of a Java/Kotlin document only: the mapper
    /// methods → their statements, plus the typed call sites → theirs. This
    /// is the half of `links` that `definitionTarget = "java"` moves out of
    /// Go to Definition into Go to Implementation (`implementation` below);
    /// the XML side's own links (ids → methods) are not part of it. The
    /// `@ResultMap` links stay in Definition in both modes (the annotation's
    /// string names a map declaration either way).
    fn xml_links(&mut self, doc: &Document) -> Vec<(Named, Location, String)> {
        let Some(project) = project_of(&doc.path) else { return Vec::new() };
        self.call_lookups = 0;
        self.call_site_lookups = 0;
        let interfaces = match doc.language.as_str() {
            "kotlin" => kotlin::parse(&doc.text).into_iter().filter(|m| !m.methods.is_empty()).collect(),
            "java" => vec![parse_java(&doc.text)],
            _ => Vec::new(),
        };
        let mut out: Vec<_> = interfaces
            .into_iter()
            .flat_map(|mapper| {
                let method_names: BTreeSet<String> = mapper.methods.iter().map(|(m, _)| m.name.clone()).collect();
                self.interface_links(doc, &project, mapper)
                    .into_iter()
                    .filter(move |(n, _, _)| method_names.contains(&n.name))
            })
            .collect();
        out.extend(self.call_site_links(doc, &project));
        out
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
        let grouped = DeclarationsByName::new(&decls);
        let mut resolved: BTreeMap<String, Rc<Xmls>> = BTreeMap::new();
        for site in parse_call_sites(&doc.text) {
            // The receiver's last segment is the declared name (`this.` and
            // longer chains reduce; a plain name is itself). The declaration
            // visible at the call — same-named parameters of different methods
            // stay independent.
            let Some(declared) = site.receiver.rsplit('.').next() else { continue };
            let Some(d) = grouped.visible(declared, site.range.start) else { continue };
            let type_name = d.type_name.as_str();
            let xmls = match resolved.get(type_name) {
                Some(xmls) => Rc::clone(xmls),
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
                    let xmls: Rc<Xmls> = Rc::new(self.xml_for_bounded(project, &ns, true));
                    resolved.insert(type_name.to_owned(), Rc::clone(&xmls));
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
        // A resolve after an earlier miss (the whole point of issue #7): the
        // open Java editor may still show the empty answer from before the
        // namespace existed. Ask the host to re-ask this provider (API 1.24;
        // older hosts refuse the call — ignored), so the arrows appear without
        // an edit or a tab switch.
        if !out.is_empty() {
            let _ = project.refresh_line_markers(None);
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

    /// Where Ctrl+Click goes from a Java/Kotlin mapper method or typed call:
    /// the `definitionTarget` setting — `"java"` means the mapper method's own
    /// declaration, anything else (the default is `"xml"`) means the XML
    /// statement. Read once and kept until the settings change.
    fn definition_goes_to_xml(&mut self) -> bool {
        if self.definition_target_xml.is_none() {
            self.definition_target_xml = Some(host::setting_string("definitionTarget").as_deref() != Some("java"));
        }
        self.definition_target_xml.unwrap_or(true)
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
        // editor call's deadline and making the IDE drop every marker. The
        // parsed XMLs are shared (`Rc`): they used to be cloned per call
        // site — a class with a hundred calls cloned a namespace's whole
        // parse a hundred times.
        let mut resolved: BTreeMap<String, Rc<Xmls>> = BTreeMap::new();
        // The literals' positions from one forward walk (the calls come in
        // byte order): `position()` re-reads the text from the start per call,
        // quadratic on a class with many statement-call strings.
        let mut positions = Positions::new(&doc.text);
        for call in parse_calls(&doc.text, &methods, &classes) {
            let (value, s, e) = call.statement;
            let Some((ns, id)) = value.rsplit_once('.') else { continue };
            let entry = match resolved.get(ns) {
                Some(entry) => Rc::clone(entry),
                None => {
                    let entry: Rc<Xmls> = Rc::new(self.xml_for_bounded(&project, ns, true));
                    resolved.insert(ns.to_owned(), Rc::clone(&entry));
                    entry
                }
            };
            let hit = entry.iter().find_map(|(path, xml)| {
                xml.statements.iter().find(|st| st.name == id).map(|st| (path, st))
            });
            let Some((path, target)) = hit else { continue };
            let name = Named { name: id.to_owned(), range: Range::new(positions.of(s), positions.of(e)) };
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
        let java_kotlin = matches!(doc.language.as_str(), "java" | "kotlin");
        // `definitionTarget = "java"` removes the XML jumps from Ctrl+Click
        // on a Java/Kotlin mapper method or typed call (they become
        // Ctrl+Alt+Click — `implementation` below): the IDE's default jump to
        // the declaration stays the default. What stays in Definition in
        // both modes: the XML side's ids → methods (there the method *is*
        // the declaration) and the `@ResultMap` links (the annotation names
        // a declaration either way).
        let mut out: Vec<Location> = {
            let links = self.links(doc);
            if java_kotlin && !self.definition_goes_to_xml() {
                let xml = self.xml_links(doc);
                let filtered: Vec<_> =
                    links.into_iter().filter(|(n, l, _)| !xml.iter().any(|(mn, ml, _)| mn.range == n.range && ml.range == l.range)).collect();
                filtered.into_iter().filter(|(n, ..)| contains(n.range, at)).map(|(_, l, _)| l).collect()
            } else {
                links.into_iter().filter(|(n, ..)| contains(n.range, at)).map(|(_, l, _)| l).collect()
            }
        };
        // Statement calls by name in ordinary classes: on the string literal,
        // jump to the XML statement's `id`. The string call is a reference,
        // not a declaration jump — it follows the XML in both modes.
        if java_kotlin && self.call_links_may_apply(doc) {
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
        // One info line per start: without it, "is the plugin even running?"
        // (a no-arrows report's first question) was answerable only from the
        // debug-level lookup lines, which the IDE's log file drops by default
        // (issue #7's report could not answer it from the log it had).
        host::log(
            LogLevel::Info,
            "activate: mybatis-helper starting (mapper ↔ XML navigation; namespace lookups log at info)",
        );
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
                    self.definition_target_xml = None;
                    // A settings change may alter which XMLs match: restart any sweep.
                    self.sweep = None;
                }
                Event::FileOpened(path) => self.on_file_opened(path),
                // An edited or deleted mapper XML: its parse is stale, and a
                // deleted one must not be served from the index either. An
                // XML created or changed may also prove a "missing" namespace
                // exists now — the negative entries are dropped.
                Event::FileSaved(path) => {
                    self.invalidate(path);
                    self.drop_stale_misses(path);
                }
                Event::FilesChanged(batch) => {
                    for path in batch.created.iter().chain(&batch.modified).chain(&batch.removed) {
                        self.invalidate(path);
                        self.drop_stale_misses(path);
                    }
                }
                _ => {}
            }
        }
    }

    fn run_command(&mut self, id: &str, ctx: &Invocation, _arg: Option<&str>) -> Result<Option<String>, Error> {
        match id {
            // The editor context menu's two camel-case entries.
            "camel.copy" => run_camel_copy(ctx, false),
            "camel.copy.upper" => run_camel_copy(ctx, true),
            // The editor context menu's CDATA entry.
            "cdata.wrap" => run_cdata_wrap(ctx),
            _ => Err(Error::NotFound(format!("command {id}"))),
        }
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

/// Go to Implementation (Ctrl+Alt+Click / Ctrl+Alt+B): the counterpart of the
/// `definitionTarget` setting. With the default (`"xml"`) Go to Definition
/// already lands on the XML statement, so this answers nothing and the IDE's
/// usual implementation results stand. With `"java"` (Go to Definition stays
/// on the mapper method's declaration) this is where the XML statement lives:
/// a mapper method's and a typed call's Ctrl+Alt+Click jump there, and an XML
/// statement id's Ctrl+Alt+Click jumps back to the mapper method — the XML
/// statement *is* the mapper method's implementation.
impl LanguageFeatures for Navigator {
    fn implementation(&mut self, doc: &Document, at: Position) -> Vec<Location> {
        if self.definition_goes_to_xml() {
            return Vec::new();
        }
        match doc.language.as_str() {
            "java" | "kotlin" => {
                let xml = self.xml_links(doc);
                xml.into_iter().filter(|(n, ..)| contains(n.range, at)).map(|(_, l, _)| l).collect()
            }
            "xml" => self.links(doc).into_iter().filter(|(n, ..)| contains(n.range, at)).map(|(_, l, _)| l).collect(),
            _ => Vec::new(),
        }
    }
}

/// Alt+Enter on a mapper interface's method: *Generate XML statement* — and
/// *Create mapper XML* when the namespace has no file at all. Both resolve on
/// pick (the offer must answer in 50 ms; the resolution may search the
/// project), apply as one undoable workspace edit, and open the XML.
impl FileActions for Navigator {
    fn file_actions(&mut self, doc: &Document, selection: Range) -> Vec<FileAction> {
        // Java mapper interfaces only (Kotlin's signatures are the Kotlin
        // scanner's shape; its generator follows the same template later).
        if doc.language != "java" {
            return Vec::new();
        }
        // The caret position: a single-point selection (the caret) or the
        // method-name range the host passes on Alt+Enter. Anything wider than
        // one line offers nothing.
        let at = if selection.start.line == selection.end.line { selection.start } else { return Vec::new() };
        let Some(m) = method_at_caret(&doc.text, at) else { return Vec::new() };
        let data = format!("{GENERATE_DATA_PREFIX}{}", m.name);
        vec![FileAction {
            title: format!("Generate XML statement: {}", m.name),
            kind: Some("quickfix".into()),
            preferred: true,
            operations: Vec::new(),
            edits: Vec::new(),
            open: None,
            data: Some(data),
        }]
    }

    fn resolve_file_action(&mut self, doc: &Document, action: FileAction) -> Result<FileAction, Error> {
        let Some(data) = action.data.as_deref().and_then(|d| d.strip_prefix(GENERATE_DATA_PREFIX)) else {
            return Ok(action);
        };
        let method = data.to_owned();
        let Some(project) = project_of(&doc.path) else { return Err(Error::Failed("no project".into())) };
        let java = parse_java(&doc.text);
        let Some(name) = java.name.clone() else { return Err(Error::Failed("not a mapper interface".into())) };
        // Every method the XML lacks: one pick fills all of them (a
        // five-method interface missing its XML gets a whole file), not just
        // the one under the caret.
        let xmls = self.xml_for(&project, &name);
        let mut missing: Vec<GeneratedMethod> = Vec::new();
        for (named, params) in &java.methods {
            let known = xmls.iter().any(|(_, xml)| xml.statements.iter().any(|s| s.name == named.name));
            if known {
                continue;
            }
            if named.name == method {
                // The picked method: recover its full signature from the text.
                if let Some(g) = method_signature(&doc.text, named, params) {
                    missing.push(g);
                }
            } else {
                // The others: no caret to anchor the signature — the template
                // falls back to a name-only statement (a `<select>` skeleton
                // the user fills; still saves the boilerplate).
                missing.push(GeneratedMethod { name: named.name.clone(), ret: None, params: Vec::new() });
            }
        }
        if missing.is_empty() {
            host::notify(NotificationLevel::Info, "MyBatis Helper", "Every method already has an XML statement.");
            return Err(Error::Cancelled);
        }
        let indent = "    ";
        let templates: Vec<String> = missing.iter().map(statement_template).collect();
        if xmls.is_empty() {
            // No file declares the namespace: create the standard-layout one.
            let simple = name.rsplit('.').next().unwrap_or(&name).to_owned();
            let path = format!("src/main/resources/mapper/{simple}.xml");
            let text = fresh_mapper_xml(&name, &templates, indent);
            return Ok(FileAction {
                title: action.title,
                kind: action.kind,
                preferred: true,
                operations: vec![FileOperation::Create { path: path.clone(), text, overwrite: false }],
                edits: Vec::new(),
                open: Some(path),
                data: None,
            });
        }
        // Append to the file holding the namespace — the first of them (a
        // namespace's several files each serve their own statements; the
        // first is where a generator's output belongs). Insert before
        // `</mapper>`, matching the file's own indentation.
        let (xml_path, _) = &xmls[0];
        let text = project.read_file(xml_path).unwrap_or_else(|_| String::new());
        let indent = file_indent(&text);
        let rendered: Vec<String> = templates.iter().map(|t| indent_statements(t, &indent)).collect();
        let insert_at = text.rfind("</mapper>").unwrap_or(text.len());
        // The statements go on their own lines before the closing tag,
        // separated by one blank line from the last statement.
        let mut insert = String::new();
        for (i, t) in rendered.iter().enumerate() {
            if i > 0 {
                insert.push('\n');
            }
            insert.push_str(t);
            insert.push('\n');
        }
        // Byte offset → the edit's position; the insertion point sits after
        // the last non-whitespace before `</mapper>`, on its own line.
        let before = &text[..insert_at];
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        let line_no = before[..line_start].matches('\n').count() as u32;
        let blank_above = before[..line_start].trim_end().is_empty() || before[line_start..].trim().is_empty();
        let _ = blank_above;
        let pos = Position::new(line_no, utf16_len(&before[line_start..]));
        Ok(FileAction {
            title: action.title,
            kind: action.kind,
            preferred: true,
            operations: Vec::new(),
            edits: vec![(
                xml_path.clone(),
                vec![TextEdit { range: Range::new(pos, pos), text: insert }],
            )],
            open: Some(xml_path.clone()),
            data: None,
        })
    }
}

/// A file's own statement indentation: the leading whitespace of the first
/// statement tag (`  <select` → two spaces), falling back to four.
fn file_indent(text: &str) -> String {
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('<') && trimmed != "<mapper" && !trimmed.starts_with("<?") && !trimmed.starts_with("<!") {
            let n = line.len() - trimmed.len();
            if n > 0 {
                return line[..n].to_owned();
            }
        }
    }
    "    ".to_owned()
}

/// Re-indent a rendered statement to the target file's indentation: the
/// template's own two-space base becomes the file's indent, a line nested
/// deeper (`    #{id}`) keeps its two extra spaces on top of it.
fn indent_statements(template: &str, indent: &str) -> String {
    template
        .lines()
        .map(|l| {
            let body = l.trim_start();
            let extra = (l.len() - body.len()).saturating_sub(2);
            format!("{indent}{}{body}", " ".repeat(extra))
        })
        .collect::<Vec<_>>()
        .join("\n")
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
    fn mapper_xmls(&mut self, project: &Project, namespace: &str) -> Xmls {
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
//   id attribute and the Java method name are both definitions of it, so a
//   call string resolves to every definition (the XML id and each same-named
//   method). No marker spells this key: a method name is shared by its
//   overloads, so the same key's definitions would make two overloads'
//   arrows jump to each other;
// - `xstmt:{namespace}.{id}` — the XML-only statement definition: the gutter
//   arrow on a mapper method spells this key, so its target is a statement
//   or nothing (no XML, no arrow; overloads never target each other) —
//   see [`XML_STMT_PREFIX`];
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
register_plugin!(Navigator, providers, indexing, search, language_features, file_actions);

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
        // The ids seen more than once in this file: their `xstmt:` key stays
        // unpublished (an ambiguous id would only multiply the arrow targets).
        // One count over the ids — not a rescan per statement.
        let mut id_counts: BTreeMap<&str, u32> = BTreeMap::new();
        for s in &xml.statements {
            *id_counts.entry(s.name.as_str()).or_insert(0) += 1;
        }
        for s in &xml.statements {
            let key = format!("stmt:{}.{}#", ns.name, s.name);
            if fits(&key) && in_doc(s.range) {
                let a = IndexAnchor { key: key.clone(), range: s.range };
                out.definitions.push(a.clone());
                out.markers.push(a);
            }
            // The XML-only definition of the id: a method's gutter arrow
            // spells `xstmt:`, so statements are its only targets and an
            // interface's same-named overloads never become them. A duplicate
            // id (same namespace, same file) publishes none — the id is
            // ambiguous within the file, and a second definition would only
            // add a second marker target (the interactive path resolves the
            // first).
            if !s.name.is_empty() && id_counts[s.name.as_str()] == 1 {
                let xkey = format!("{XML_STMT_PREFIX}{}.{}#", ns.name, s.name);
                if fits(&xkey) && in_doc(s.range) {
                    out.definitions.push(IndexAnchor { key: xkey, range: s.range });
                }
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
        // `#{…}` / `${…}` in the statements' bodies: a bare value references
        // the statement's parameter type's property (`parameterType="User"`,
        // `#{id}` → `prop:User.id#`, defined by the class's fields/getters —
        // or by a mapper method's own parameter should one ever publish under
        // the key). A dotted value resolves through the *first* segment's
        // type, which the index cannot see without file I/O — the interactive
        // path owns those, and nothing is published for them here (a wrong
        // key would only add wrong jump targets).
        for (occ, owner) in xml.sql_param_refs.iter().zip(&xml.sql_param_owners) {
            let Some(owner) = owner else { continue };
            if occ.name.contains('.') {
                continue;
            }
            let key = format!("prop:{owner}.{}#", occ.name);
            if fits(&key) && in_doc(occ.range) {
                out.references.push(IndexAnchor { key, range: occ.range });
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
        // resolves here). Cheap: one scan, no file I/O. The declarations are
        // also the anchors for the members below, so the whole-text scan runs
        // once (per type it used to re-run — a generated Example with inner
        // types re-scanned its 7000 lines per inner type).
        let package = doc
            .text
            .lines()
            .find_map(|l| l.trim().strip_prefix("package ").map(|p| p.trim_end_matches(';').trim().to_owned()));
        let lines = doc.text.lines().count() as u32;
        let in_doc = |range: Range| range.end.line < lines;
        let fits = |key: &str| key.len() <= MAX_KEY;
        let decls = type_declarations(&doc.text);
        for decl in &decls {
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
            for member in class_members_of(&doc.text, decl) {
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
            // A method defines its key, so Go to Definition from a call string
            // sees the method itself. Its marker is separate — see below.
            let key = format!("stmt:{}.{}#", name, m.name);
            if fits(&key) && in_doc(m.range) {
                out.definitions.push(IndexAnchor { key, range: m.range });
            }
        }
        // The methods' gutter arrows. Each spells `xstmt:` (the XML-only
        // statement key), so a target is a statement or nothing: an interface
        // that is no mapper (`GetbrnService.CallGetBrn` and its overloads)
        // draws no arrows, and two same-named methods never jump to each
        // other. Same-named overloads all carry the marker — one statement id
        // serves them all once the XML defines it, as `interface_links` does.
        for (m, _) in &java.methods {
            let key = format!("{XML_STMT_PREFIX}{}.{}#", name, m.name);
            if fits(&key) && in_doc(m.range) {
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
                // The definition of the method's `stmt:` key (Go to Definition
                // sees the method from a call string) and its marker on the
                // XML-only `xstmt:` key — see `index_java` for why they differ.
                let key = format!("stmt:{}.{}#", name, m.name);
                if fits(&key) && in_doc(m.range) {
                    out.definitions.push(IndexAnchor { key: key.clone(), range: m.range });
                }
                let key = format!("{XML_STMT_PREFIX}{}.{}#", name, m.name);
                if fits(&key) && in_doc(m.range) {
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
        // One forward-walking `Positions` for all the call strings (they come
        // in byte order): the SDK's `position()` re-reads the text from the
        // start per call — quadratic on a class with many calls, and this runs
        // on every indexed .java/.kt file.
        let mut positions = Positions::new(&doc.text);
        for call in parse_calls(&doc.text, &methods, &classes) {
            let (value, s, e) = call.statement;
            let Some((ns, id)) = value.rsplit_once('.') else { continue };
            if ns.is_empty() || id.is_empty() {
                continue;
            }
            let range = Range::new(positions.of(s), positions.of(e));
            if range.end.line >= lines {
                continue;
            }
            // The reference keeps the full `stmt:` key (Go to Definition from
            // the string may see the mapper method too); the marker spells
            // the XML-only `xstmt:` key — the arrow's target is the
            // statement, never a same-named method (overloads included).
            let key = format!("stmt:{ns}.{id}#");
            if key.len() <= MAX_KEY {
                out.references.push(IndexAnchor { key, range });
            }
            let key = format!("{XML_STMT_PREFIX}{ns}.{id}#");
            if key.len() <= MAX_KEY {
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
    ///
    /// A runtime type (`Map map = …; map.get(k)`) publishes too — and its key
    /// is defined by nobody, dead weight in the host's project-wide graph. On
    /// a service-heavy codebase these outweighed the real ones five to one
    /// (one project: 39,012 dead `tstmt:` anchors of 72,663 total), pushed the
    /// graph past the host's association budget and made every later document
    /// of the index sweep report "navigation association limit reached". A
    /// runtime type can never be a project's mapper interface, so it publishes
    /// nothing (see [`RUNTIME_TYPES`]).
    fn index_call_sites(&mut self, doc: &IndexedDocument, out: &mut Edges) {
        let lines = doc.text.lines().count() as u32;
        let decls = match doc.path.rsplit(['/', '\\']).next().unwrap_or(&doc.path).rsplit('.').next() {
            Some("kt") => kotlin_declarations(&doc.text),
            _ => java_declarations(&doc.text),
        };
        if decls.is_empty() {
            return;
        }
        let grouped = DeclarationsByName::new(&decls);
        for site in parse_call_sites(&doc.text) {
            let Some(declared) = site.receiver.rsplit('.').next() else { continue };
            let Some(d) = grouped.visible(declared, site.range.start) else { continue };
            let type_name = d.type_name.as_str();
            // The dotted check first: `java.util.Map` shares its simple name
            // with the denylisted `Map` either way.
            if type_name.contains('.') && JDK_PACKAGES.iter().any(|p| type_name.starts_with(p)) {
                continue;
            }
            let simple = type_name.rsplit('.').next().unwrap_or(type_name);
            if RUNTIME_TYPES.iter().any(|t| *t == simple) {
                continue;
            }
            let key = format!("{TYPED_STMT_PREFIX}{}.{}#", simple, site.name);
            if key.len() <= MAX_KEY && site.range.end.line < lines {
                out.references.push(IndexAnchor { key: key.clone(), range: site.range });
                out.markers.push(IndexAnchor { key, range: site.range });
            }
        }
    }
}

/// Hidden test/bench hook: `index_call_sites` without the `Navigator` trait
/// bound, so out-of-tree benches can time the call-site path alone. No
/// runtime cost; not part of the plugin's public surface.
#[doc(hidden)]
impl Navigator {
    pub fn index_call_sites_for_bench(&mut self, doc: &IndexedDocument, out: &mut Edges) {
        self.index_call_sites(doc, out);
    }
}

/// Hidden bench hook: the otherwise-private `class_members` scan.
#[doc(hidden)]
pub fn class_members_test_hook(text: &str, of: &str) -> Vec<Named> {
    class_members(text, of)
}

/// Hidden bench hook: the otherwise-private `parse_xml` scan.
#[doc(hidden)]
pub fn bench_xml_hook(text: &str) -> MapperXml {
    parse_xml(text)
}

/// The largest selection the camelCase command reads: a double-click selects a
/// word, a column of a query or an identifier — a few dozen bytes. A larger
/// selection (a whole line, a block) is not a field name, and converting
/// (copying) it silently would only surprise.
const MAX_CAMEL_INPUT: usize = 256;

/// The selection's words, whatever case it is written in: boundaries are any
/// non-letter/digit character (underscores, dots, a stray quote the
/// selection caught) and, inside a separator-free run, the camel humps —
/// `PARENT_DEPID` → `PARENT` `DEPID`, `ParentDeptId` (UpperCamelCase) →
/// `Parent` `Dept` `Id`, `parseXMLString` → `parse` `XML` `String` (an
/// upper run before a lower ends before its last upper). Empty runs are
/// skipped; digits ride with their word (`A1`).
fn camel_words(text: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for chunk in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        let chars: Vec<char> = chunk.chars().collect();
        let mut word = String::new();
        for (i, &c) in chars.iter().enumerate() {
            if i > 0 && c.is_ascii_uppercase() && chars[i - 1].is_ascii_lowercase() && !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            word.push(c);
            if c.is_ascii_uppercase()
                && chars.get(i + 1).is_some_and(|&n| n.is_ascii_lowercase())
                && word.chars().count() > 1
            {
                word.pop();
                words.push(std::mem::take(&mut word));
                word.push(c);
            }
        }
        if !word.is_empty() {
            words.push(word);
        }
    }
    words
}

/// The words' lowerCamelCase form: the first word all lowercase, every
/// following word capitalized, joined with nothing — `PARENT_DEPID` /
/// `parent_depid` → `parentDepid`, `ORDER_TOTAL_AMOUNT` →
/// `orderTotalAmount`, `getOrderList` → `getOrderList`. Input case never
/// matters — the output normalizes it. Empty or all-separator input gives
/// `None`.
pub fn to_camel_case(text: &str) -> Option<String> {
    let mut out = String::new();
    for (i, w) in camel_words(text).iter().enumerate() {
        if i == 0 {
            out.push_str(&w.to_lowercase());
        } else {
            let mut cs = w.chars();
            if let Some(first) = cs.next() {
                out.extend(first.to_uppercase());
                out.push_str(&cs.as_str().to_lowercase());
            }
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// The words' UpperCamelCase (Pascal) form: every word capitalized and
/// joined with nothing — `PARENT_DEPID` → `ParentDepid`, `parent.dept.id` →
/// `ParentDeptId`, `getOrderList` → `GetOrderList`. Same word boundaries as
/// [`to_camel_case`]; `None` when nothing convertible.
pub fn to_pascal_case(text: &str) -> Option<String> {
    let mut out = String::new();
    for w in camel_words(text) {
        let mut cs = w.chars();
        if let Some(first) = cs.next() {
            out.extend(first.to_uppercase());
            out.push_str(&cs.as_str().to_lowercase());
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// The camel-case commands (`camel.copy` lower, `camel.copyUpper` upper —
/// the editor context menu's two entries): the selection — what a
/// double-click on a column or field picks — becomes lowerCamelCase or
/// UpperCamelCase and goes to the clipboard. A cursor (an empty selection),
/// a too large selection or a non-identifier says so in a notification and
/// does nothing; several selections copy the first (the one the menu was
/// opened on). Returns `Ok(None)`: the notification already says what
/// happened.
fn run_camel_copy(ctx: &Invocation, upper: bool) -> Result<Option<String>, Error> {
    let editor = ctx.editor().ok_or_else(|| Error::Failed("no file is open".into()))?;
    let selections = editor.selections()?;
    let first = selections.first().ok_or_else(|| Error::Failed("no selection".into()))?;
    if first.is_empty() {
        host::notify(NotificationLevel::Info, "MyBatis Helper", "Select a field first (double-click it), then convert.");
        return Ok(None);
    }
    let doc = editor.document()?;
    let Some(text) = doc.text_in(*first) else {
        host::notify(NotificationLevel::Info, "MyBatis Helper", "The selection is outside the document.");
        return Ok(None);
    };
    let trimmed = text.trim();
    if trimmed.len() > MAX_CAMEL_INPUT {
        host::notify(
            NotificationLevel::Info,
            "MyBatis Helper",
            "The selection is too long to be a field name; select one identifier.",
        );
        return Ok(None);
    }
    let converted = if upper { to_pascal_case(trimmed) } else { to_camel_case(trimmed) };
    match converted {
        Some(camel) => {
            host::copy_to_clipboard(&camel)?;
            host::notify(NotificationLevel::Info, "MyBatis Helper", &format!("Copied {camel}"));
            Ok(None)
        }
        None => {
            host::notify(NotificationLevel::Info, "MyBatis Helper", "The selection has no letters or digits to convert.");
            Ok(None)
        }
    }
}

/// The CDATA markers, with the escape note: XML has no way to hold the
/// sequence `]]>` inside a CDATA section — a selection containing one cannot
/// be wrapped faithfully, so the command refuses it rather than write broken
/// XML.
const CDATA_OPEN: &str = "<![CDATA[";
const CDATA_CLOSE: &str = "]]>";

/// The largest selection the CDATA command wraps: a statement's SQL body or a
/// comparison — a few kilobytes at most. A larger selection is a mistake (a
/// whole file) and wrapping it silently would only surprise.
const MAX_CDATA_INPUT: usize = 64 * 1024;

/// The editor context menu's CDATA entry: the selection is wrapped in
/// `<![CDATA[…]]>` in place — one undoable change, the selection left
/// covering the original text between the markers. A cursor (an empty
/// selection), a too large selection, or a selection containing `]]>` (XML
/// cannot hold that sequence inside a CDATA section) says so in a
/// notification and does nothing. Several selections wrap the first (the one
/// the menu was opened on). Returns `Ok(None)`: the notification already
/// says what happened.
fn run_cdata_wrap(ctx: &Invocation) -> Result<Option<String>, Error> {
    let editor = ctx.editor().ok_or_else(|| Error::Failed("no file is open".into()))?;
    let selections = editor.selections()?;
    let Some(first) = selections.first() else {
        return Err(Error::Failed("no selection".into()));
    };
    if first.is_empty() {
        host::notify(NotificationLevel::Info, "MyBatis Helper", "Select the SQL text first (double-click or drag), then wrap it in CDATA.");
        return Ok(None);
    }
    let doc = editor.document()?;
    let Some(text) = doc.text_in(*first) else {
        host::notify(NotificationLevel::Info, "MyBatis Helper", "The selection is outside the document.");
        return Ok(None);
    };
    if text.len() > MAX_CDATA_INPUT {
        host::notify(NotificationLevel::Info, "MyBatis Helper", "The selection is too large to wrap in CDATA.");
        return Ok(None);
    }
    // Already wrapped: trim the markers off before re-wrapping, so running
    // the command twice does not nest `<![CDATA[<![CDATA[…]]>]]>` — the
    // second run unwraps and rewraps to the same text. An inner `]]>` means
    // the prefix/suffix match spanned more than one wrapper (or nested ones):
    // not a single wrapper, keep the text as is.
    let body: &str = match text.strip_prefix(CDATA_OPEN).and_then(|t| t.strip_suffix(CDATA_CLOSE)) {
        Some(inner) if inner.contains(CDATA_CLOSE) => text,
        Some(inner) => inner,
        None => text,
    };
    if body.contains(CDATA_CLOSE) {
        host::notify(
            NotificationLevel::Info,
            "MyBatis Helper",
            "The selection contains `]]>`, which cannot live inside a CDATA section.",
        );
        return Ok(None);
    }
    let wrapped = format!("{CDATA_OPEN}{body}{CDATA_CLOSE}");
    // One edit on the first selection only (several selections wrap the one
    // the menu was opened on), retried once if the user typed in between —
    // the same staleness dance `transform_selections` does. Both attempts
    // stale: say so and leave the text alone.
    for _ in 0..2 {
        let doc = editor.document()?;
        if let Err(Error::Stale) =
            editor.apply_edits(doc.version, &[TextEdit { range: *first, text: wrapped.clone() }])
        {
            continue;
        }
        host::notify(NotificationLevel::Info, "MyBatis Helper", "Wrapped the selection in CDATA.");
        return Ok(None);
    }
    host::notify(NotificationLevel::Info, "MyBatis Helper", "The document changed while wrapping; try again.");
    Ok(None)
}

/// ===== Statement generation (issue #8) =====
///
/// A mapper interface with no XML statement for a method: **Show Context
/// Actions** (Alt+Enter) offers *Generate XML statement* on the method (and
/// *Create mapper XML* when the whole file is missing), computed as a file
/// action so the created file joins the same undoable workspace edit.

/// The `data` reference of the generated actions: the method's name — ids are
/// unique in a namespace, and the resolve step re-parses the interface anyway
/// (the file may have changed between offer and pick; a vanished method
/// cancels).
const GENERATE_DATA_PREFIX: &str = "generate-statement:";

/// The one method the caret sits on (a Java mapper interface): its parsed
/// form plus the signature pieces the template needs (return type, parameter
/// types). Re-runs the same scan `parse_java` uses, over the statement the
/// caret is in — `scan_declaration`'s spans recover the types, which
/// `parse_java` (marker-oriented) does not keep.
fn method_at_caret(text: &str, at: Position) -> Option<GeneratedMethod> {
    let java = parse_java(text);
    // The caret must sit on one of the parsed method names (the generator
    // offers nothing elsewhere).
    let (named, _) = java.methods.iter().find(|(m, _)| contains(m.range, at))?;
    method_signature(text, named, &[])
}

/// A mapper method with the pieces the statement template needs.
struct GeneratedMethod {
    name: String,
    /// The declared return type (`List<User>`), `None` for `void`.
    ret: Option<String>,
    /// `(type, name)` in declaration order (`@Param` names win nowhere here —
    /// the SQL placeholder follows the parameter name, `#{name}`).
    params: Vec<(String, String)>,
}

/// The picked method's full signature, recovered from the interface's text at
/// its parsed name range.
fn method_signature(text: &str, named: &Named, _params: &[Param]) -> Option<GeneratedMethod> {
    let byte = offset(text, named.range.start)?;
    // The method's statement: from the name back to the previous statement
    // boundary and forward to its `;`.
    let stmt_start = text[..byte].rfind(['\n', ';', '{', '}']).map_or(0, |i| i + 1);
    let stmt_end = text[byte..].find(';').map_or(text.len(), |i| byte + i);
    let stmt = &text[stmt_start..stmt_end];
    let decl = scan_declaration(stmt)?;
    // Return type: the text before the method name — annotations already
    // skipped by `scan_declaration` (they sit between `@…(…)` and the type),
    // so the head is just whitespace and the type: `@Select("…") List<User> find`
    // → `List<User>`, `User find` → `User`, a bare `find` → `None`.
    let head = stmt[..decl.name.0].trim();
    let ret = if head.ends_with('>') {
        // A generic (`List<User>`): back to the matching `<`, then to its
        // type's first character.
        let mut depth = 0i32;
        let mut end = head.len();
        for (i, c) in head.char_indices().rev() {
            match c {
                '>' => depth += 1,
                '<' => {
                    depth -= 1;
                    if depth == 0 {
                        end = i;
                        break;
                    }
                }
                _ => {}
            }
        }
        let start = head[..end].char_indices().rev().find(|&(_, c)| !ident(c)).map_or(0, |(p, _)| p);
        Some(head[start..].to_owned())
    } else {
        last_ident(head).map(|(name, _, _)| name).filter(|n| n != "void")
    };
    // Parameter types, in order, from the parens span: each parameter is
    // `@Param("x")? Type name` (`@Param` skipped); the type is the run before
    // the parameter's name — the SQL placeholder follows the parameter name.
    let list = &stmt[decl.parens.0 + 1..decl.parens.1];
    let mut ps: Vec<(String, String)> = Vec::new();
    for (s, e) in param_spans(list) {
        let p = list[s..e].trim();
        let Some((name, _, _)) = last_ident(p) else { continue };
        let before = p[..p.len() - name.len()].trim_end();
        let ty = strip_param_annotation(before);
        if ty.is_empty() {
            continue;
        }
        ps.push((ty, name));
    }
    Some(GeneratedMethod { name: named.name.clone(), ret, params: ps })
}

/// The byte spans of a parameter list's top-level parts (the same split
/// `params_of` does, without name resolution).
fn param_spans(list: &str) -> Vec<(usize, usize)> {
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
    parts.into_iter().filter(|(s, e)| !list[*s..*e].trim().is_empty()).collect()
}

/// `@Param("id") ` off the head of a parameter, leaving its type: a single
/// leading annotation is all a mapper parameter carries; anything else
/// (`final` etc.) is dropped token-wise.
fn strip_param_annotation(before: &str) -> String {
    let mut rest = before.trim();
    if rest.starts_with('@') {
        // Skip the annotation name and, when present, its parenthesized args.
        let after_name = rest[1..].find(|c: char| !ident(c) && c != '.').map_or(rest.len(), |i| 1 + i);
        rest = rest[after_name..].trim_start();
        if let Some(stripped) = rest.strip_prefix('(') {
            let bytes = stripped.as_bytes();
            let (mut depth, mut i) = (1usize, 0usize);
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'"' | b'\'' => i = skip_string(bytes, i),
                    b'(' => {
                        depth += 1;
                        i += 1;
                    }
                    b')' => {
                        depth -= 1;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            rest = stripped[i.min(bytes.len())..].trim_start();
        }
    }
    // Modifiers have no place in a statement template.
    rest.split_whitespace().filter(|w| *w != "final").collect::<Vec<_>>().join(" ")
}

/// The declared type of the parameter whose SQL name sits at `at` in the
/// interface's text: the statement back to its boundary (like
/// `method_signature`), its declaration and parameter spans, the parameter
/// whose name matches — by the same rule `params_of` names them (`@Param`
/// value wins, else the parameter's last identifier) — and its type by
/// [`strip_param_annotation`]. This is the second segment of a dotted
/// `#{user.name}`'s lookup: the segments after the first resolve against the
/// parameter type's fields. `None` when the text moved (an edit raced the
/// parse) or the parameter is untyped.
fn param_type_at(text: &str, at: Position) -> Option<String> {
    let byte = offset(text, at)?;
    // The parameter's own name: the identifier run at the cursor's offset.
    let end = text[byte..].char_indices().find(|&(_, c)| !ident(c)).map_or(text.len(), |(n, _)| byte + n);
    let name = &text[byte..end];
    if name.is_empty() || !name.chars().all(ident) {
        return None;
    }
    // The statement around it, back to the previous boundary and forward to
    // its `;` (the same recovery `method_signature` does).
    let stmt_start = text[..byte].rfind(['\n', ';', '{', '}']).map_or(0, |i| i + 1);
    let stmt_end = text[byte..].find(';').map_or(text.len(), |i| byte + i);
    let stmt = &text[stmt_start..stmt_end];
    let decl = scan_declaration(stmt)?;
    let list = &stmt[decl.parens.0 + 1..decl.parens.1];
    for (s, e) in param_spans(list) {
        let p = &list[s..e];
        // The parameter's SQL name, spelled as `params_of` spells it: the
        // `@Param("user")` value, or the last identifier. The name at `at` is
        // one or the other — a match is the parameter's own text either way.
        let sql_name = match p.find("@Param(\"") {
            Some(q) => {
                let name_start = q + 8;
                p[name_start..].chars().take_while(|&c| c != '"').collect::<String>()
            }
            None => last_ident(p).map(|(n, _, _)| n).unwrap_or_default(),
        };
        if sql_name != name {
            continue;
        }
        // The declared type: everything before the parameter's *own* last
        // identifier, `@Param` and friends stripped.
        let ty_span = last_ident(p).map(|(_, ps, _)| ps).unwrap_or(0);
        let ty = strip_param_annotation(p[..ty_span].trim_end());
        if ty.is_empty() {
            return None;
        }
        // The type as spelled (`User`, `List<User>`, a dotted FQN): the
        // lookup takes its last identifier (`type_for` proves the file).
        return Some(ty);
    }
    None
}

/// The statement template for `m`: `select` with `resultType` (a returning
/// method), `insert` (with `parameterType` when there is exactly one object
/// parameter) / `update` / `delete` otherwise. Parameters become `#{…}`
/// placeholders, one per line. `insert`/`update`/`delete` pick their tag from
/// the method name's verb; a wrong guess costs one rename.
fn statement_template(m: &GeneratedMethod) -> String {
    // The verb names the tag: `insert`/`update`/`delete` stay themselves even
    // when the method returns the affected-row count (`int insert(…)`). A
    // returning method with no write verb is a `select` with its
    // `resultType`; a void one is an `update`-shaped skeleton (the name had
    // no verb to refine it).
    let (tag, extra) = match (&m.ret, tag_for(&m.name)) {
        (_, Some(verb)) => {
            let extra = if verb == "insert" && m.params.len() == 1 {
                m.params.first().map(|(ty, _)| {
                    let t = ty.rsplit('.').next().unwrap_or(ty);
                    format!(" parameterType=\"{t}\"")
                })
            } else {
                None
            }
            .unwrap_or_default();
            (verb, extra)
        }
        (Some(ret), None) => {
            let simple = ret.rsplit('.').next().unwrap_or(ret);
            ("select", format!(" resultType=\"{simple}\""))
        }
        (None, None) => ("update", String::new()),
    };
    let mut s = format!("<{tag} id=\"{}\"{extra}>\n", m.name);
    for (_, name) in &m.params {
        s.push_str(&format!("    #{{{name}}}\n"));
    }
    s.push_str(&format!("</{tag}>"));
    s
}

/// The statement tag a `void` method's name suggests: `insert`/`update`/
/// `delete` by prefix, `update` otherwise (`save`, `mark`… are writes in a
/// mapper far more often than reads, and a wrong guess costs one rename).
/// The write verb a method name declares: `Some("insert"|"update"|"delete")`
/// when the name starts with (or contains) one of them (`remove` counts as
/// `delete`, `save`/`add` as `update`), `None` when it names no write —
/// `findById`, `search`, `getUser` — leaving the tag to the return type.
fn tag_for(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    for t in ["insert", "update", "delete"] {
        if lower.starts_with(t) {
            return Some(t);
        }
    }
    if lower.contains("insert") {
        Some("insert")
    } else if lower.contains("delete") || lower.contains("remove") {
        Some("delete")
    } else if lower.contains("update") || lower.contains("save") || lower.contains("add") {
        Some("update")
    } else {
        None
    }
}

/// A fresh mapper XML file for the namespace `ns`: the DOCTYPE every MyBatis
/// XML carries, then the statements. The layout follows the standard Maven
/// shape (`src/main/resources/mapper/<Simple>.xml`); `resolve` only creates
/// the folder the file needs.
fn fresh_mapper_xml(ns: &str, statements: &[String], indent: &str) -> String {
    let mut s = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    s.push_str("<!DOCTYPE mapper PUBLIC \"-//mybatis.org//DTD Mapper 3.0//EN\" \"http://mybatis.org/dtd/mybatis-3-mapper.dtd\">\n");
    s.push_str(&format!("<mapper namespace=\"{ns}\">\n\n"));
    for (i, st) in statements.iter().enumerate() {
        for line in st.lines() {
            s.push_str(indent);
            s.push_str(line);
            s.push('\n');
        }
        if i + 1 < statements.len() {
            s.push('\n');
        }
    }
    s.push_str("\n</mapper>\n");
    s
}

#[cfg(test)]
mod tests;
