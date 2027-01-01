use super::*;
use openidea_plugin::mock::MockHost;
use openidea_plugin::{FilesChanged, TextMatch, TextSearch};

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
    // The XML's arrows: namespace (1), ids (2, 5) — and the `#{id}` / `#{user}`
    // placeholders' lines (3, 6), each jumping to the Kotlin parameter.
    assert_eq!(marker_lines(n.line_markers(&xml)), [1, 2, 3, 5, 6]);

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
    assert_eq!(markers, ["ns:com.acme.UserMapper#", "xstmt:com.acme.UserMapper.findById#", "xstmt:com.acme.UserMapper.insert#", "xstmt:com.acme.UserMapper.search#"]);
    // Statement calls by name in a Kotlin class index like the Java side's.
    let calls = "class UserService {\n    fun get(id: Long) {\n        session.selectList(\"com.acme.UserMapper.findById\", id)\n    }\n}\n";
    let edges = n.index(&indexed("src/main/kotlin/UserService.kt", calls));
    let (defs, refs, markers) = keys(&edges);
    assert_eq!(defs, Vec::<String>::new());
    assert_eq!(refs, ["stmt:com.acme.UserMapper.findById#"]);
    assert_eq!(markers, ["xstmt:com.acme.UserMapper.findById#"], "the string call's marker spells the XML-only key");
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
            "xstmt:com.acme.UserMapper.findById#", // the XML-only key a method's arrow spells
            "xstmt:com.acme.UserMapper.insert#",
        ]
    );
    assert_eq!(refs, ["type:User#"], "the bare `resultType` is published under its simple name");
    assert_eq!(markers, ["ns:com.acme.UserMapper#", "stmt:com.acme.UserMapper.#", "stmt:com.acme.UserMapper.findById#", "stmt:com.acme.UserMapper.insert#"], "the XML side's own arrows stay the `stmt:` keys");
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
            "xstmt:com.acme.UserMapper.find#",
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
/// reference the statement keys. The methods' markers spell `xstmt:` (the
/// XML-only key) so overloads never become each other's targets.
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
    assert_eq!(markers, ["ns:com.acme.UserMapper#", "xstmt:com.acme.UserMapper.findById#", "xstmt:com.acme.UserMapper.insert#", "xstmt:com.acme.UserMapper.search#"]);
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
    assert_eq!(markers, ["xstmt:com.acme.UserMapper.findById#", "xstmt:com.acme.UserMapper.insert#", "xstmt:com.acme.UserMapper.nostmt#", "xstmt:missingMapper.gone#"], "one marker per call site, spelled on the XML-only key");
    // The first call's range covers the string value on its line.
    let first = edges.references.iter().find(|a| a.key == "stmt:com.acme.UserMapper.findById#").unwrap();
    assert_eq!(first.range.start, Position::new(4, 43));
}

/// Two same-named overloads in an interface that is no mapper share their
/// `stmt:` key; the markers spell the XML-only `xstmt:` key, so the methods
/// do not become each other's arrow targets (issue #3: the two-parameter
/// overload's arrow jumped to the one-parameter one and back), and a
/// duplicate method name keeps only the first occurrence's marker.
#[test]
fn indexes_overloads_without_cross_markers() {
    const OVERLOADED: &str = concat!(
        "package com.acme;\n\n",
        "public interface GetbrnService {\n",
        "    GetbrnIo CallGetBrn(GetbrnIo getbrnIO, GetbrnCache getbrnCache);\n\n",
        "    GetbrnIo CallGetBrn(GetbrnIo getbrnIO);\n",
        "}\n",
    );
    let mut n = Navigator::default();
    let edges = n.index(&indexed("/project/src/main/java/com/acme/GetbrnService.java", OVERLOADED));
    let (defs, refs, markers) = keys(&edges);
    // The definitions still name both methods (Go to Definition from a call
    // string may see each)…
    assert_eq!(
        defs,
        ["ns:com.acme.GetbrnService#", "stmt:com.acme.GetbrnService.CallGetBrn#", "type:GetbrnService#", "type:com.acme.GetbrnService#"]
    );
    assert!(refs.is_empty());
    // …but the one statement marker is the `xstmt:` key, published once for
    // the first occurrence: with no XML in the project it resolves to
    // nothing, so no arrow at all — never an arrow onto the other overload.
    // (The interface declaration keeps its `ns:` arrow to the XML's
    // namespace, if one appears.)
    assert_eq!(markers, ["ns:com.acme.GetbrnService#", "xstmt:com.acme.GetbrnService.CallGetBrn#"]);
    let marker = edges.markers.iter().find(|a| a.key.starts_with("xstmt:")).unwrap();
    assert_eq!(marker.range.start.line, 3, "the first overload owns the name's single marker");
}

/// A duplicate statement id in one XML file publishes no `xstmt:` definition
/// (the id is ambiguous within the file), while every `stmt:` definition and
/// marker is kept as before.
#[test]
fn indexes_duplicate_xml_ids_without_xstmt() {
    const DUPLICATED: &str = concat!(
        "<?xml version=\"1.0\"?>\n",                          // 0
        "<mapper namespace=\"com.acme.UserMapper\">\n",       // 1
        "  <select id=\"find\">select 1</select>\n",          // 2
        "  <select id=\"find\">select 2</select>\n",          // 3
        "</mapper>\n",                                        // 4
    );
    let mut n = Navigator::default();
    let edges = n.index(&indexed("/project/src/main/resources/mapper/UserMapper.xml", DUPLICATED));
    let (defs, _, markers) = keys(&edges);
    assert_eq!(defs, ["ns:com.acme.UserMapper#", "stmt:com.acme.UserMapper.find#", "tstmt:UserMapper.find#"]);
    assert_eq!(markers, ["ns:com.acme.UserMapper#", "stmt:com.acme.UserMapper.find#"]);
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

/// A bare refid whose `<sql>` lives in *another file of the same namespace*:
/// the generator's layout (`mapper/Foo.xml` + a hand-written
/// `mapper/extend/Foo.xml`, its `Base_Column_List` in the base) splits a
/// namespace over several files, and the extension's includes must follow
/// (issue #11). The same fall-through serves a bare `resultMap=`/`select=`
/// whose id the current file lacks.
#[test]
fn navigates_a_refid_into_the_namespaces_other_file() {
    let host = MockHost::install();
    host.add_file(
        "src/main/java/com/acme/OrderMapper.java",
        "package com.acme;\npublic interface OrderMapper {\n}\n",
    );
    const BASE: &str = concat!(
        "<?xml version=\"1.0\"?>\n",
        "<mapper namespace=\"com.acme.OrderMapper\">\n",
        "  <sql id=\"Base_Column_List\">id, total</sql>\n",
        "</mapper>\n"
    );
    const EXT: &str = concat!(
        "<?xml version=\"1.0\"?>\n",
        "<mapper namespace=\"com.acme.OrderMapper\">\n",
        "  <select id=\"find\">\n",
        "    select <include refid=\"Base_Column_List\"/> from orders\n",
        "  </select>\n",
        "</mapper>\n"
    );
    const BASE_TEXT: &str = BASE;
    const EXT_TEXT: &str = EXT;
    host.add_file("src/main/resources/mapper/OrderMapper.xml", BASE);
    host.add_file("src/main/resources/mapper/extend/OrderMapper.xml", EXT);
    // The mock keeps only the last handler: this one answers the namespace
    // lookups with *both* files of the split namespace.
    host.on_search(move |query, _| {
        assert!(query.regex && query.include == ["**/*.xml"], "{query:?}");
        let namespace = query.pattern.split(r#"["']"#).nth(1).unwrap_or_default().replace('\\', "");
        let mut matches = Vec::new();
        for (path, text) in [
            ("src/main/resources/mapper/OrderMapper.xml", BASE_TEXT),
            ("src/main/resources/mapper/extend/OrderMapper.xml", EXT_TEXT),
        ] {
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
    host.add_file("pom.xml", "<project/>");
    let mut n = Navigator::default();
    let ext = doc("/project/src/main/resources/mapper/extend/OrderMapper.xml", "xml", EXT);
    let base = doc("/project/src/main/resources/mapper/OrderMapper.xml", "xml", BASE);

    // The extension's bare `refid` follows into the base file.
    let line = EXT.lines().nth(3).unwrap();
    let col = line.find("Base_Column_List").unwrap() as u32;
    let got = n.definition(&ext, Position::new(3, col + 2));
    assert_eq!(got.len(), 1);
    assert!(got[0].path.ends_with("mapper/OrderMapper.xml"), "{}", got[0].path);
    assert_eq!(got[0].range.start, Position::new(2, 11));

    // A refid no file of the namespace declares still resolves to nothing.
    let line = EXT.lines().nth(3).unwrap();
    let col = line.find("Base_Column_List").unwrap() as u32;
    let text = EXT.replace("Base_Column_List", "Missing_Columns");
    let ext2 = doc("/project/src/main/resources/mapper/extend/OrderMapper.xml", "xml", &text);
    assert!(n.definition(&ext2, Position::new(3, col + 2)).is_empty());

    // The base file's own namespace line still jumps to the interface.
    let ns = n.definition(&base, Position::new(1, 25));
    assert_eq!(ns.len(), 1);
    assert!(ns[0].path.ends_with("OrderMapper.java"));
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

const PARAM_JAVA: &str = concat!(
    "package com.acme;\n",
    "import org.apache.ibatis.annotations.Param;\n",
    "public interface UserMapper {\n",
    "    User load(@Param(\"user\") User u, @Param(\"id\") long id);\n",
    "    int count(User query);\n",
    "}\n"
);

const PARAM_XML: &str = concat!(
    "<?xml version=\"1.0\"?>\n",                                    // 0
    "<mapper namespace=\"com.acme.UserMapper\">\n",                 // 1
    "  <select id=\"load\" parameterType=\"User\">\n",              // 2
    "    select * from users\n",                                    // 3
    "    where id = #{id} and name = #{user.name}\n",               // 4
    "    and nick = #{user.nickname}\n",                            // 5
    "    and dept = #{user.dept.name}\n",                           // 6
    "    and st = #{unknown}\n",                                    // 7
    "  </select>\n",                                                // 8
    "  <select id=\"count\" parameterType=\"User\">\n",             // 9
    "    select count(*) from users where name = #{name}\n",        // 10
    "  </select>\n",                                                // 11
    "</mapper>\n",                                                  // 12
);

const PARAM_USER_JAVA: &str = concat!(
    "package com.acme;\n",
    "public class User {\n",
    "    private String name;\n",
    "    private String nickname;\n",
    "    private Dept dept;\n",
    "    public String getName() { return name; }\n",
    "}\n"
);

/// `#{…}` in the XML statements' bodies jumps to the method's `@Param` /
/// parameter; a dotted value's last segment (`#{user.name}`) to the
/// parameter type's field — the parameter may spell its Java name
/// differently (`@Param("user") User u`), the SQL name is what matches. A
/// bare value on a single-PO statement (`parameterType`, no `@Param`) jumps
/// to the PO's field.
#[test]
fn navigates_xml_placeholders_to_params_and_fields() {
    let host = MockHost::install();
    host.add_file("src/main/java/com/acme/UserMapper.java", PARAM_JAVA);
    host.add_file("src/main/java/com/acme/User.java", PARAM_USER_JAVA);
    add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", PARAM_XML);
    host.add_file("pom.xml", "<project/>");
    let mut n = Navigator::default();
    let xml = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", PARAM_XML);
    let java = parse_java(PARAM_JAVA);

    // The bare `#{id}` on line 4 → the `@Param("id") long id` parameter.
    let line = PARAM_XML.lines().nth(4).unwrap();
    let col = line.find("#{id}").unwrap() as u32 + 3;
    let got = n.definition(&xml, Position::new(4, col));
    let want = java.methods[0].1.iter().find(|p| p.name == "id").unwrap().range;
    assert_eq!(got, vec![Location { path: "/project/src/main/java/com/acme/UserMapper.java".into(), range: want }]);

    // The dotted `#{user.name}` on the same line → the `User` class's
    // `name` field; the link sits on `name`, not the whole placeholder.
    let col = line.find("#{user.name}").unwrap() as u32 + 9;
    let got = n.definition(&xml, Position::new(4, col));
    assert_eq!(got.len(), 1);
    assert!(got[0].path.ends_with("User.java"), "{}", got[0].path);
    assert_eq!(got[0].range, Range::new(Position::new(2, 19), Position::new(2, 23)));

    // The getter-only property `nickname` resolves to `getNickname`... none
    // written here — `nickname` is a plain field, found by name.
    let line5 = PARAM_XML.lines().nth(5).unwrap();
    let col = line5.find("#{user.nickname}").unwrap() as u32 + 13;
    let got = n.definition(&xml, Position::new(5, col));
    assert_eq!(got.len(), 1);
    assert!(got[0].path.ends_with("User.java"));

    // A three-segment path (`user.dept.name`) resolves its last segment
    // against the parameter type as written (no member-type walk): `dept`
    // is not a field of `User` spelled so — nothing (the interactive path
    // stays two-segment; three segments lose nothing already navigable).
    let line6 = PARAM_XML.lines().nth(6).unwrap();
    let col = line6.find("#{user.dept.name}").unwrap() as u32 + 13;
    let got = n.definition(&xml, Position::new(6, col));
    assert!(got.is_empty(), "{got:?}");

    // A value no parameter carries and the parameter type has no field of:
    // nothing (the placeholder is inert, like before this feature).
    let line7 = PARAM_XML.lines().nth(7).unwrap();
    let col = line7.find("#{unknown}").unwrap() as u32 + 3;
    assert!(n.definition(&xml, Position::new(7, col)).is_empty());

    // A bare value on the single-PO statement (`count(User query)`, no
    // `@Param`): the `User` class's `name` field — the parameter's own name
    // is `query`, so the value falls to the `parameterType`.
    let line10 = PARAM_XML.lines().nth(10).unwrap();
    let col = line10.find("#{name}").unwrap() as u32 + 3;
    let got = n.definition(&xml, Position::new(10, col));
    assert_eq!(got.len(), 1);
    assert!(got[0].path.ends_with("User.java"), "{}", got[0].path);
}

/// The background index publishes the same jumps for the placeholders the
/// host's graph can resolve: a bare value under the statement's
/// `parameterType` (`prop:User.name#`), defined by the class's members.
#[test]
fn indexes_xml_placeholders() {
    let _host = MockHost::install();
    let mut n = Navigator::default();
    let edges = n.index(&indexed("/project/src/main/resources/mapper/UserMapper.xml", PARAM_XML));
    let (defs, refs, markers) = keys(&edges);
    assert_eq!(
        refs,
        ["prop:User.id#", "prop:User.name#", "prop:User.unknown#", "type:User#"],
        "the bare values reference the parameterType's property; the dotted ones publish nothing (their type needs file I/O)"
    );
    assert!(defs.iter().any(|k| k == "tstmt:UserMapper.load#"), "the statements' own keys are unchanged");
    let _ = markers;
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
        [
            (1, "Go to interface UserMapper"),
            (6, "Go to UserMapper.findById()"),
            (6, "Go to resultMap userMap"),
            (7, "Go to findById(id)"),
        ],
        "the `#{{id}}` on line 7 jumps to the method's parameter"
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

/// The scanners' work scales linearly with the file: each used to call the
/// SDK's `position()` — which re-reads the text from the start on every
/// call — once per call site / brace, so one large service file (the
/// enterprise shape: hundreds of calls and braces) burned the whole
/// 5-billion-fuel call budget and crashed the plugin on every background
/// indexing pass over it. The ranges themselves must stay exact: a
/// forward-walking `Positions` answers the same line/column as the SDK's
/// full re-scan.
#[test]
fn scans_a_large_class_in_linear_time_with_exact_ranges() {
    // A class with 400 typed call sites over 400 methods (≈1,200 braces) and
    // 400 string calls: enough sites that a quadratic scan visibly
    // quadruples when doubled, a linear one does not.
    let mut java = String::from("package service;\npublic class BigService {\n");
    for i in 0..400 {
        java.push_str(&format!(
            "    public Object m{i}(UserMapper userMapper, Object p) {{\n        return userMapper.q{i}(p);\n    }}\n"
        ));
    }
    java.push_str("    public Object byName(Object p) {\n        return session.selectList(\"com.acme.UserMapper.findById\", p);\n    }\n}\n");
    // Exact ranges on the first and last site, cross-checked against the
    // SDK's own full re-scan (`position`).
    let sites = parse_call_sites(&java);
    assert_eq!(sites.len(), 401);
    let first = java.find(".q0(").unwrap() + 1;
    let last = java.find(".q399(").unwrap() + 1;
    for at in [first, last] {
        let site = sites.iter().find(|s| s.name.starts_with('q') && position(&java, at) == s.range.start).expect("the site sits at its own offset");
        assert_eq!(site.range.start, position(&java, at));
        assert_eq!(site.range.end, position(&java, at + site.name.len()));
    }
    let decls = java_declarations(&java);
    assert_eq!(decls.len(), 802, "every parameter and no false pair: {decls:?}");
    // Every declaration's recorded position sits on its own name (checked
    // against the SDK's byte-offset answer, so any drift in the
    // forward-walking `Positions` shows here).
    for d in &decls {
        let at = offset(&java, d.at).expect("a valid position");
        assert!(java[at..].starts_with(&d.name), "{d:?} sits on `{}`", &java[at..at + d.name.len() + 2]);
    }
    // The per-`}` back-fill sweeps the block's own declarations, never all
    // of `out`: with 802 declarations and ~1,200 closes a full sweep per
    // close would be ~10^6 position reads — the assertion above (every
    // declaration's position matches the SDK's answer) already fails under
    // any drift, and this bounds the shapes the back-fill must keep: a
    // parameter's scope ends at its method's closing line.
    let (params, locals) = (decls.iter().filter(|d| d.type_name == "UserMapper").count(), decls.iter().filter(|d| d.type_name == "Object").count());
    assert_eq!((params, locals), (400, 401), "400 mapper parameters + 401 Object parameters (one per method plus byName): {params}/{locals}");
    // The string-call path (index entry): every call string is found, its
    // range still exact.
    let host = MockHost::install();
    host.add_file("src/main/java/service/BigService.java", &java);
    let mut n = Navigator::default();
    let edges = n.index(&indexed(
        "/project/src/main/java/service/BigService.java",
        &java.replace("userMapper.q", "session.selectList(\"com.acme.UserMapper.\").q"),
    ));
    let (_, refs, _) = keys(&edges);
    assert_eq!(refs.iter().filter(|k| **k == "stmt:com.acme.UserMapper.findById#").count(), 1, "the string call is indexed");
}

/// A Kotlin class's declaration scan keeps exact positions at the same
/// linear cost (the `}`-back-fill used to sweep all declarations per close,
/// and each position re-read the file from its head).
#[test]
fn scans_a_large_kotlin_class_in_linear_time_with_exact_ranges() {
    let mut kotlin = String::from("class BigService {\n");
    for i in 0..400 {
        kotlin.push_str(&format!("    fun m{i}(userMapper: UserMapper, p: Object) {{\n        userMapper.q{i}(p)\n    }}\n"));
    }
    kotlin.push_str("}\n");
    let decls = kotlin_declarations(&kotlin);
    assert_eq!(decls.len(), 800);
    for d in decls.iter().step_by(97) {
        let at = offset(&kotlin, d.at).expect("a valid position");
        assert!(kotlin[at..].starts_with(&d.name), "`name:` sits on its name: {d:?}");
    }
    // Every mapper-typed parameter's scope ends at its own method's brace:
    // the back-fill never leaks another method's close into it.
    let last = decls.iter().rev().find(|d| d.type_name == "UserMapper").unwrap();
    let (open, close) = last.block.expect("a parameter is scoped to its block");
    assert!(close > open, "the block's close was back-filled: {last:?}");
    assert_eq!(position(&kotlin, kotlin.rfind('}').unwrap_or(0)).line, close, "the scope's close is the method's own brace line");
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

/// A Java text block (`"""…"""`) is data, not code: its body must be skipped
/// by every scanner, and a non-ASCII char inside it must not stall any
/// ident-run loop (the 0.7.4 crash, issue #6 — `。`'s first byte 0xE3 cast
/// to char reads `ã`, entered the member arm, whose char-based run scan
/// found nothing and stepped nowhere until the 5-billion-fuel budget died).
#[test]
fn scans_text_blocks_with_full_width_punctuation() {
    // The issue's minimal repro, through the public index entry point: the
    // background indexer died on exactly this file. (A host is needed: the
    // file's quotes route the index through the configured call methods.)
    let _host = setup();
    let repro = "package demo;\nclass Repro {\n    String s = \"\"\"\n        。\n        \"\"\";\n}\n";
    let mut n = Navigator::default();
    let edges = n.index(&indexed("/project/src/main/java/demo/Repro.java", repro));
    let (defs, _, _) = keys(&edges);
    assert!(
        defs.iter().any(|k| k == "type:demo.Repro#" || k == "type:Repro#"),
        "the class is indexed despite the text block: {defs:?}"
    );
    // The field `s` is a real member (`s =` at member level, before the
    // block); the block's own `name =`-shaped lines coin nothing.
    let props: Vec<_> = defs.iter().filter(|k| k.starts_with("prop:")).collect();
    assert_eq!(props, ["prop:demo.Repro.s#"], "only the field itself is a member: {props:?}");
    // Directly: members of a class whose text block holds SQL shapes. `sql`
    // and `real` are the real fields (`sql =` before the block); the block's
    // own `name =` shape coins nothing.
    let class = "class Foo {\n    String sql = \"\"\"\n        select id, name = :x\n        from users\n        \"\"\";\n    int real;\n}\n";
    let members: Vec<_> = class_members(class, "Foo").into_iter().map(|m| m.name).collect();
    assert_eq!(members, ["sql", "real"], "the text block's `name =` shapes are content: {members:?}");
    // An unterminated text block (being typed) ends the scan, never loops —
    // and the field `sql` before it is still a member, while the block's
    // full-width punctuation coins nothing.
    let open = "class Foo {\n    String sql = \"\"\"\n        。";
    let members: Vec<_> = class_members(open, "Foo").into_iter().map(|m| m.name).collect();
    assert_eq!(members, ["sql"], "an unterminated text block ends the scan: {members:?}");
    // An escaped quote before the closing delimiter (`\"""`) is content.
    let escaped = "class Foo {\n    String s = \"\"\"a\\\"\"\"b\"\"\";\n    int real;\n}";
    let members: Vec<_> = class_members(escaped, "Foo").into_iter().map(|m| m.name).collect();
    assert_eq!(members, ["s", "real"], "`\\\"\"\"` does not close the block: {members:?}");
    // The non-ASCII member arm still reads non-ASCII *identifiers* (the
    // 0.7.2 fixture) — the fix narrows nothing.
    let non_ascii = "class Foo {\n    String 名字;\n    String s = \"\"\"\n        。\n        \"\"\";\n}";
    let members: Vec<_> = class_members(non_ascii, "Foo").into_iter().map(|m| m.name).collect();
    assert_eq!(members, ["名字", "s"], "a non-ASCII field stays a member beside a text block: {members:?}");
    // Plain (non-block) strings are still line-bounded: an unclosed quote on
    // one line must not swallow the next line's full-width punctuation into
    // the same trap.
    let broken = "class Foo {\n    String s = \"\n    。\n}\n";
    let _members = class_members(broken, "Foo");
    // Annotation SQL in a text block: `#{…}` params and completion keep
    // working (the delimiters are stripped like plain quotes).
    let annotated = "interface M {\n    @Select(\"\"\"\n        select * from users where id = #{id}\n        \"\"\")\n    User findById(long id);\n}\n";
    let java = parse_java(annotated);
    assert_eq!(java.annotation_sql.len(), 1, "the text block SQL is found: {java:?}");
    let sql = &java.annotation_sql[0];
    assert_eq!(sql.params.len(), 1);
    assert_eq!(sql.params[0].name, "id");
    // A statement call by name whose string is a text block.
    let calls = "class S {\n    void q() {\n        session.selectList(\"\"\"\n            com.acme.UserMapper.findById\n            \"\"\");\n    }\n}\n";
    let refs = parse_calls(calls, &["selectList".to_owned()], &[]);
    assert_eq!(refs.len(), 1, "the text block's statement is a call: {refs:?}");
    assert_eq!(refs[0].statement.0, "com.acme.UserMapper.findById", "the delimiters are stripped: {refs:?}");
    // A plain string still parses the same as ever (the text-block branch
    // must not eat single-quoted strings).
    let plain = "class S {\n    void q() {\n        session.selectList(\"com.acme.UserMapper.findById\");\n    }\n}\n";
    let refs = parse_calls(plain, &["selectList".to_owned()], &[]);
    assert_eq!(refs.len(), 1, "{refs:?}");
    assert_eq!(refs[0].statement.0, "com.acme.UserMapper.findById", "{refs:?}");
    assert_eq!(refs[0].statement.1, plain.find("\"com").unwrap() + 1, "the range still excludes the quotes");
    assert_eq!(refs[0].statement.2, plain.rfind('"').unwrap(), "{refs:?}");
    // Kotlin raw strings (the same `"""` shape) were already handled by the
    // Kotlin tokenizer — a guard that the shared skip change does not affect
    // their path.
    let kotlin_raw = "class S {\n    val sql = \"\"\"\n        。\n    \"\"\"\n    fun q() {\n        userMapper.findById(1)\n    }\n}\n";
    assert!(parse_call_sites(kotlin_raw).iter().any(|s| s.name == "findById"), "{kotlin_raw}");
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
    let early = DeclarationsByName::new(&decls).visible("mapper", Position::new(0, 0));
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
        DeclarationsByName::new(&decls).visible("mapper", Position::new(3, 20)).map(|d| d.type_name.as_str()),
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
        DeclarationsByName::new(&decls).visible("mapper", Position::new(6, 22)).map(|d| d.type_name.as_str()),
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
    // The typed call sites keep their `tstmt:` markers (the XML defines that
    // key, the interface's methods never do); the string call's marker moved
    // to its `xstmt:` key.
    assert_eq!(
        markers,
        ["tstmt:UserMapper.findById#", "tstmt:UserMapper.insert#", "xstmt:com.acme.UserMapper.findById#"]
    );
    // The reference sits on the method name, not the whole call.
    let site = edges.references.iter().find(|a| a.key == "tstmt:UserMapper.findById#").unwrap();
    assert_eq!(site.range.start, Position::new(3, 50));
}

/// Runtime-typed receivers publish nothing: a `Map map`/`String s` local's
/// `map.get(k)`/`s.isEmpty()` can only be a same-file method or another
/// library's API — never a mapper statement — so its dead `tstmt:` key
/// (defined by nobody, weight in the host's project-wide association graph)
/// must not be published, while the mapper-typed call sites around it do.
/// (The v0.7.4 regression fix: one project carried 39,012 dead anchors of
/// 72,663 total and pushed the graph past the host's association budget.)
#[test]
fn skips_runtime_typed_call_sites() {
    let _host = MockHost::install();
    let mut n = Navigator::default();
    const MIXED: &str = concat!(
        "package com.acme;\n",
        "import java.util.Map;\n",
        "public class UserService {\n",
        "    private UserMapper userMapper;\n",
        "    public User find(Map<String, Object> params, long id) {\n",
        "        params.get(\"id\");\n",
        "        String s = String.valueOf(id);\n",
        "        s.isEmpty();\n",
        "        java.util.List<Object> list = new java.util.ArrayList<>();\n",
        "        list.add(params);\n",
        "        userMapper.findById(id);\n",
        "        this.userMapper.insert(params);\n",
        "        return userMapper.selectPlain(id);\n",
        "    }\n",
        "}\n",
    );
    let edges = n.index(&indexed("/project/src/main/java/com/acme/UserService.java", MIXED));
    let (_, refs, markers) = keys(&edges);
    // Only the mapper-typed sites survive, all three of them.
    assert_eq!(
        refs,
        [
            "tstmt:UserMapper.findById#",
            "tstmt:UserMapper.insert#",
            "tstmt:UserMapper.selectPlain#"
        ],
        "runtime-typed sites publish nothing, mapper-typed ones all survive: {refs:?}"
    );
    assert_eq!(markers, refs, "each survivor keeps its marker: {markers:?}");
    // The dead keys the old index published for these shapes.
    for dead in ["tstmt:Map.get#", "tstmt:String.isEmpty#", "tstmt:List.add#", "tstmt:String.valueOf#"] {
        assert!(
            !refs.iter().any(|k| k == dead),
            "`{dead}` is defined by nobody and must not be published: {refs:?}"
        );
    }
    // A dotted JDK type (`java.util.Map`) is skipped by the package check
    // before the simple-name denylist even runs.
    const DOTTED: &str = concat!(
        "package com.acme;\n",
        "public class OtherService {\n",
        "    public void q(java.util.Map<String, Object> params) {\n",
        "        params.get(\"id\");\n",
        "    }\n",
        "}\n",
    );
    let edges = n.index(&indexed("/project/src/main/java/com/acme/OtherService.java", DOTTED));
    let (_, refs, _) = keys(&edges);
    assert!(!refs.iter().any(|k| k.starts_with("tstmt:")), "the dotted JDK type publishes nothing: {refs:?}");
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


// --- the camelCase context-menu command (`camel.copy`) -------------------------

#[test]
fn converts_names_to_camel_case() {
    // lowerCamelCase: first word lowercase, the rest capitalized, no joiner.
    // Separators (underscore, dot, space, a stray quote) mark the words.
    assert_eq!(to_camel_case("PARENT_DEPID").as_deref(), Some("parentDepid"));
    assert_eq!(to_camel_case("parent_depid").as_deref(), Some("parentDepid"));
    assert_eq!(to_camel_case("ORDER_TOTAL_AMOUNT").as_deref(), Some("orderTotalAmount"));
    assert_eq!(to_camel_case("USER_A1_ID").as_deref(), Some("userA1Id"));
    assert_eq!(to_camel_case("create_time").as_deref(), Some("createTime"));
    assert_eq!(to_camel_case("parent.dept.id").as_deref(), Some("parentDeptId"));
    assert_eq!(to_camel_case("'PARENT_ID'").as_deref(), Some("parentId"));
    // UpperCamelCase / camel input: the humps are the word boundaries.
    assert_eq!(to_camel_case("ParentDeptId").as_deref(), Some("parentDeptId"));
    assert_eq!(to_camel_case("parentDeptId").as_deref(), Some("parentDeptId"));
    assert_eq!(to_camel_case("getOrderList").as_deref(), Some("getOrderList"));
    assert_eq!(to_camel_case("UserName").as_deref(), Some("userName"));
    // An upper run before a lower ends before its last upper.
    assert_eq!(to_camel_case("parseXMLString").as_deref(), Some("parseXmlString"));
    // Pascal: every word capitalized, same boundaries.
    assert_eq!(to_pascal_case("PARENT_DEPID").as_deref(), Some("ParentDepid"));
    assert_eq!(to_pascal_case("parent.dept.id").as_deref(), Some("ParentDeptId"));
    assert_eq!(to_pascal_case("getOrderList").as_deref(), Some("GetOrderList"));
    assert_eq!(to_pascal_case("userName").as_deref(), Some("UserName"));
    assert_eq!(to_pascal_case("parseXMLString").as_deref(), Some("ParseXmlString"));
    assert_eq!(to_pascal_case("___"), None);
    // Nothing convertible: None; digits alone are kept.
    assert_eq!(to_camel_case("___"), None);
    assert_eq!(to_camel_case(""), None);
    assert_eq!(to_camel_case("123"), Some("123".into()));
}

/// Both commands read the focused editor's first selection, copy its camel
/// form and say what they copied; a cursor alone does nothing.
#[test]
fn camel_copy_commands_use_the_selection() {
    let host = MockHost::install();
    let line = "        select PARENT_DEPID, parent_name from sys_dept";
    host.open_editor(
        "/project/src/main/resources/mapper/DeptMapper.xml",
        "xml",
        &format!("{line}\n"),
        // Double-click picked `PARENT_DEPID` (columns 15..27 on line 0).
        &[(0, 15, 0, 27)],
    );
    let ctx = host.invocation();

    // Lower camelCase.
    Navigator::default().run_command("camel.copy", &ctx, None).unwrap();
    assert_eq!(host.clipboard().as_deref(), Some("parentDepid"));
    assert!(host.notifications()[0].body.contains("parentDepid"));

    // Upper camelCase (Pascal).
    Navigator::default().run_command("camel.copy.upper", &ctx, None).unwrap();
    assert_eq!(host.clipboard().as_deref(), Some("ParentDepid"));
    assert!(host.notifications()[1].body.contains("ParentDepid"));

    // A cursor (an empty selection) is told to select a field first.
    host.open_editor("/project/a.xml", "xml", "x", &[(0, 0, 0, 0)]);
    let ctx = host.invocation();
    Navigator::default().run_command("camel.copy", &ctx, None).unwrap();
    assert!(host.notifications().last().unwrap().body.contains("Select a field"));

    // An unknown command is still an error.
    assert!(Navigator::default().run_command("nope", &ctx, None).is_err());
}

// --- the CDATA context-menu command (`cdata.wrap`) ------------------------------

/// The CDATA command wraps the first selection in `<![CDATA[…]]>` in place,
/// one undoable edit; a cursor, a `]]>`-bearing selection or a re-wrap of an
/// already wrapped selection behave as documented.
#[test]
fn cdata_wrap_command_edits_the_selection() {
    let host = MockHost::install();

    // A where-clause with XML-hostile characters gets wrapped in place.
    let line = "        select * from users where age < 18 and name != 'a' and id > 10";
    host.open_editor(
        "/project/src/main/resources/mapper/UserMapper.xml",
        "xml",
        &format!("{line}\n"),
        // The SQL after `where ` (columns 34..70 on line 0).
        &[(0, 34, 0, 70)],
    );
    let ctx = host.invocation();
    Navigator::default().run_command("cdata.wrap", &ctx, None).unwrap();
    let expect = "        select * from users where <![CDATA[age < 18 and name != 'a' and id > 10]]>\n";
    assert_eq!(host.editor_text(), expect, "the markers go around the selection, nothing else moves");
    assert!(host.notifications().last().unwrap().body.contains("Wrapped"));

    // Running it again on the wrapped text unwraps and rewraps — idempotent,
    // no nested `<![CDATA[<![CDATA[`.
    let doc = host.editor_text();
    let start = doc.find("<![CDATA[").unwrap();
    let end = doc.find("]]>").unwrap() + 3;
    host.open_editor(
        "/project/src/main/resources/mapper/UserMapper.xml",
        "xml",
        &doc,
        &[(0, start as u32, 0, end as u32)],
    );
    let ctx = host.invocation();
    Navigator::default().run_command("cdata.wrap", &ctx, None).unwrap();
    assert_eq!(host.editor_text(), expect, "a second wrap is a no-op on the text");

    // A cursor (an empty selection) is told to select text first.
    host.open_editor("/project/a.xml", "xml", "abc", &[(0, 1, 0, 1)]);
    let ctx = host.invocation();
    Navigator::default().run_command("cdata.wrap", &ctx, None).unwrap();
    assert!(host.notifications().last().unwrap().body.contains("Select the SQL text"));
    assert_eq!(host.editor_text(), "abc", "nothing is inserted at a cursor");

    // A selection containing `]]>` cannot be wrapped: XML has no escape for
    // that sequence inside CDATA, so the command refuses.
    host.open_editor("/project/b.xml", "xml", "x = array[i]]>y", &[(0, 0, 0, 14)]);
    let ctx = host.invocation();
    Navigator::default().run_command("cdata.wrap", &ctx, None).unwrap();
    assert!(host.notifications().last().unwrap().body.contains("]]>"));
    assert_eq!(host.editor_text(), "x = array[i]]>y", "the refusing case edits nothing");

    // Several selections: only the first (the menu's) is wrapped.
    host.open_editor("/project/c.xml", "xml", "aaa bbb", &[(0, 0, 0, 3), (0, 4, 0, 7)]);
    let ctx = host.invocation();
    Navigator::default().run_command("cdata.wrap", &ctx, None).unwrap();
    assert_eq!(host.editor_text(), "<![CDATA[aaa]]> bbb", "the second selection is untouched");

    // The wrapped text is one undoable edit on a live document: a plain
    // single-quoted SQL fragment survives its own quote characters.
    host.open_editor("/project/d.xml", "xml", "name like '%x%'", &[(0, 0, 0, 15)]);
    let ctx = host.invocation();
    Navigator::default().run_command("cdata.wrap", &ctx, None).unwrap();
    assert_eq!(host.editor_text(), "<![CDATA[name like '%x%']]>");
}

/// The issue-7 repro project under `tmp/issue7-repro/`, run through the real
/// parsers end to end: the fixture must produce two-way navigation (interface
/// markers → XML statements, XML ids → interface methods, string calls in the
/// service → statements). Guards the fixture against drift.
#[test]
fn issue7_repro_project_navigates_both_ways() {
    const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../tmp/issue7-repro");
    let java_text = std::fs::read_to_string(format!("{ROOT}/src/main/java/com/acme/mapper/UserMapper.java")).unwrap();
    let xml_text = std::fs::read_to_string(format!("{ROOT}/src/main/resources/mapper/UserMapper.xml")).unwrap();
    let svc_text = std::fs::read_to_string(format!("{ROOT}/src/main/java/com/acme/service/UserService.java")).unwrap();

    // The interface parses to the FQN the XML's namespace spells.
    let java = parse_java(&java_text);
    assert_eq!(java.name.as_deref(), Some("com.acme.mapper.UserMapper"));
    assert_eq!(java.methods.iter().map(|(m, _)| m.name.as_str()).collect::<Vec<_>>(), ["findById", "findAll", "insert"]);

    // The XML's namespace matches, its ids cover the methods.
    let xml = parse_xml(&xml_text);
    assert_eq!(xml.namespace.as_ref().map(|n| n.name.as_str()), Some("com.acme.mapper.UserMapper"));
    assert_eq!(xml.statements.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["findById", "findAll", "insert"]);

    // End to end on the mock host: arrows on the interface, jumps from the XML.
    let host = MockHost::install();
    host.add_file("src/main/java/com/acme/mapper/UserMapper.java", &java_text);
    host.add_file("src/main/resources/mapper/UserMapper.xml", &xml_text);
    let pom = std::fs::read_to_string(format!("{ROOT}/pom.xml")).unwrap();
    host.add_file("pom.xml", &pom);
    let xml_for_search = xml_text.clone();
    host.on_search(move |query, _| {
        assert!(query.regex && query.include == ["**/*.xml"], "{query:?}");
        let namespace = query.pattern.split(r#"["']"#).nth(1).unwrap_or_default().replace('\\', "");
        let line = xml_for_search.lines().position(|l| l.contains(&format!("namespace=\"{namespace}\"")));
        let matches = line
            .map(|line| TextMatch {
                location: Location {
                    path: "/project/src/main/resources/mapper/UserMapper.xml".into(),
                    range: Range::new(Position::new(line as u32, 0), Position::new(line as u32, 0)),
                },
                line: String::new(),
            })
            .into_iter()
            .collect();
        Ok(TextSearch { matches, limit_hit: false })
    });
    let mut n = Navigator::default();

    let iface = doc("/project/src/main/java/com/acme/mapper/UserMapper.java", "java", &java_text);
    let markers = n.line_markers(&iface);
    assert_eq!(markers.iter().map(|m| m.line).collect::<Vec<_>>(), [10, 12, 14], "arrows on all three methods");
    assert_eq!(markers[0].tooltip, "Go to UserMapper.xml: findById");

    let xml_doc = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", &xml_text);
    let to_java = n.definition(&xml_doc, Position::new(15, 20)); // on `findById` (1-based line 16)
    assert_eq!(to_java.len(), 1);
    assert!(to_java[0].path.ends_with("UserMapper.java"));
    let markers = n.line_markers(&xml_doc);
    assert_eq!(markers[0].tooltip, "Go to interface UserMapper");

    // The service's string calls find their statements.
    let svc = doc("/project/src/main/java/com/acme/service/UserService.java", "java", &svc_text);
    let markers = n.line_markers(&svc);
    assert_eq!(markers.len(), 3, "an arrow per call string");
    assert!(markers.iter().all(|m| m.tooltip.contains("UserMapper")));
}

/// ===== Issue #8: statement generation + definition target =====

const GEN_JAVA: &str = concat!(
    "package com.acme.mapper;\n",
    "\n",
    "public interface UserMapper {\n",
    "    User findById(@Param(\"id\") Long id);\n",
    "\n",
    "    int insert(User user);\n",
    "\n",
    "    List<User> search(String name, int limit);\n",
    "\n",
    "    void markDeleted(@Param(\"id\") Long id);\n",
    "}\n",
);

/// The signature recovery reads return types and parameter types the marker
/// parser does not keep: `@Param` names win in placeholders, generics
/// (`List<User>`) land in `resultType`, dotted types shorten to their simple
/// name (MyBatis aliases), `void` maps by the method name's verb.
#[test]
fn recovers_method_signatures_for_the_template() {
    let caret = |name: &str| {
        let java = parse_java(GEN_JAVA);
        let (m, _) = java.methods.iter().find(|(mm, _)| mm.name == name).unwrap();
        m.range.start
    };
    let m = method_at_caret(GEN_JAVA, caret("findById")).unwrap();
    assert_eq!((m.name.as_str(), m.ret.as_deref(), m.params.len()), ("findById", Some("User"), 1));
    assert_eq!(m.params[0], ("Long".to_owned(), "id".to_owned()));

    let m = method_at_caret(GEN_JAVA, caret("search")).unwrap();
    assert_eq!((m.name.as_str(), m.ret.as_deref()), ("search", Some("List<User>")));
    assert_eq!(m.params.len(), 2);
    assert_eq!(m.params[0], ("String".to_owned(), "name".to_owned()));

    let m = method_at_caret(GEN_JAVA, caret("markDeleted")).unwrap();
    assert_eq!((m.name.as_str(), m.ret.as_deref()), ("markDeleted", None));

    let m = method_at_caret(GEN_JAVA, caret("insert")).unwrap();
    assert_eq!((m.name.as_str(), m.ret.as_deref()), ("insert", Some("int")));
}

#[test]
fn templates_follow_the_method_shape() {
    let t = statement_template(&GeneratedMethod {
        name: "findById".into(),
        ret: Some("User".into()),
        params: vec![("Long".into(), "id".into())],
    });
    assert_eq!(t, "<select id=\"findById\" resultType=\"User\">\n    #{id}\n</select>");

    // insert: the single object parameter becomes `parameterType`, the tag
    // follows the verb.
    let t = statement_template(&GeneratedMethod {
        name: "insertUser".into(),
        ret: None,
        params: vec![("com.acme.User".into(), "user".into())],
    });
    assert_eq!(t, "<insert id=\"insertUser\" parameterType=\"User\">\n    #{user}\n</insert>");

    // update: no parameterType (two params or a verb-named map), tag by name.
    let t = statement_template(&GeneratedMethod {
        name: "updateUser".into(),
        ret: None,
        params: vec![("Long".into(), "id".into()), ("String".into(), "name".into())],
    });
    assert!(t.starts_with("<update id=\"updateUser\">"));
    assert!(t.contains("#{id}"));
    // A returning method still follows a write verb in its name (the count
    // an insert/update/delete returns is normal); no resultType on writes.
    let t = statement_template(&GeneratedMethod {
        name: "updateReturning".into(),
        ret: Some("int".into()),
        params: vec![],
    });
    assert!(t.starts_with("<update id=\"updateReturning\">"), "{t}");
    let t = statement_template(&GeneratedMethod {
        name: "insertUser".into(),
        ret: Some("int".into()),
        params: vec![("com.acme.User".into(), "user".into())],
    });
    assert!(t.starts_with("<insert id=\"insertUser\" parameterType=\"User\">"), "{t}");
}

/// A fresh file: DOCTYPE, the namespace, every statement, the closing tag.
#[test]
fn fresh_xml_holds_all_statements() {
    let t = fresh_mapper_xml(
        "com.acme.mapper.UserMapper",
        &["<select id=\"findById\" resultType=\"User\">\n    #{id}\n</select>".into(), "<delete id=\"remove\">\n</delete>".into()],
        "    ",
    );
    assert!(t.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE mapper"));
    assert!(t.contains("<mapper namespace=\"com.acme.mapper.UserMapper\">"));
    assert!(t.contains("    <select id=\"findById\" resultType=\"User\">"));
    assert!(t.contains("    <delete id=\"remove\">"));
    assert!(t.ends_with("\n</mapper>\n"));
}

/// The whole Alt+Enter flow on the mock host: an interface with a mapping XML
/// missing one method's statement; the offered action resolves to an edit
/// inserting the statement before `</mapper>`, at the file's own indent.
#[test]
fn generates_the_missing_statement_into_the_existing_xml() {
    let xml = concat!(
        "<?xml version=\"1.0\"?>\n",
        "<mapper namespace=\"com.acme.mapper.UserMapper\">\n",
        "  <select id=\"findById\" resultType=\"User\">\n",
        "    select * from users where id = #{id}\n",
        "  </select>\n",
        "</mapper>\n",
    );
    let host = MockHost::install();
    host.add_file("src/main/java/com/acme/mapper/UserMapper.java", GEN_JAVA);
    host.add_file("src/main/resources/mapper/UserMapper.xml", xml);
    add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", xml);
    host.add_file("pom.xml", "<project/>");
    let mut n = Navigator::default();
    let iface = doc("/project/src/main/java/com/acme/mapper/UserMapper.java", "java", GEN_JAVA);
    let java = parse_java(GEN_JAVA);
    let (insert_m, _) = java.methods.iter().find(|(m, _)| m.name == "insert").unwrap();
    let mut actions = n.file_actions(&iface, Range::new(insert_m.range.start, insert_m.range.start));
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].title, "Generate XML statement: insert");
    assert!(actions[0].operations.is_empty() && actions[0].edits.is_empty(), "resolved on pick");

    let resolved = n.resolve_file_action(&iface, actions.remove(0)).unwrap();
    assert!(resolved.operations.is_empty(), "existing XML: an edit, not a create");
    let (path, edits) = &resolved.edits[0];
    assert!(path.ends_with("UserMapper.xml"));
    assert_eq!(edits.len(), 1);
    assert!(resolved.open.as_deref().unwrap().ends_with("UserMapper.xml"));
    // Applying the edit to the XML text lands inside `</mapper>` at the
    // file's two-space indent, parameters nested one level deeper.
    let at = offset(xml, edits[0].range.start).unwrap();
    let mut out = String::new();
    out.push_str(&xml[..at]);
    out.push_str(&edits[0].text);
    out.push_str(&xml[at..]);
    assert!(out.contains("  <insert id=\"insert\" parameterType=\"User\">"), "{out}");
    assert!(out.contains("\n    #{user}\n  </insert>"));
    assert!(out.rfind("<insert").unwrap() < out.rfind("</mapper>").unwrap());
}

/// No XML at all: the action creates the standard-layout file with every
/// missing method's statement.
#[test]
fn creates_the_xml_when_the_namespace_has_no_file() {
    let host = MockHost::install();
    host.add_file("src/main/java/com/acme/mapper/UserMapper.java", GEN_JAVA);
    add_mapper(&host, "src/main/resources/mapper/UserMapper.xml", "<?xml version=\"1.0\"?>\n<mapper namespace=\"com.acme.mapper.UserMapper\">\n</mapper>\n");
    host.add_file("pom.xml", "<project/>");
    let mut n = Navigator::default();
    let iface = doc("/project/src/main/java/com/acme/mapper/UserMapper.java", "java", GEN_JAVA);
    let java = parse_java(GEN_JAVA);
    let (m, _) = java.methods.first().unwrap();
    let actions = n.file_actions(&iface, Range::new(m.range.start, m.range.start));
    assert_eq!(actions.len(), 1);
    // The mock's `add_mapper` answers the namespace search with an empty XML
    // file (so the namespace "exists"), but `read_file` returns that text and
    // the resolve appends there. To exercise the *create* branch, resolve a
    // namespace no file declares: point `data` at an unknown interface.
    let action = FileAction {
        title: "Generate XML statement: findById".into(),
        kind: Some("quickfix".into()),
        preferred: true,
        operations: vec![],
        edits: vec![],
        open: None,
        data: Some("generate-statement:findById".into()),
    };
    let doc2 = doc("/project/src/main/java/com/acme/other/OtherMapper.java", "java", "package com.acme.other;\npublic interface OtherMapper {\n    void doIt(Long id);\n}\n");
    let resolved = n.resolve_file_action(&doc2, action).unwrap();
    assert_eq!(resolved.operations.len(), 1);
    match &resolved.operations[0] {
        FileOperation::Create { path, text, overwrite } => {
            assert_eq!(path, "src/main/resources/mapper/OtherMapper.xml");
            assert!(!overwrite);
            assert!(text.contains("<mapper namespace=\"com.acme.other.OtherMapper\">"));
            assert!(text.contains("<update id=\"doIt\">"), "a void method's verb maps to update: {text}");
        }
        other => panic!("expected Create, got {other:?}"),
    }
    assert_eq!(resolved.open.as_deref(), Some("src/main/resources/mapper/OtherMapper.xml"));
}

/// The caret outside a method name offers nothing; a Kotlin file offers
/// nothing (the generator is Java-only in this cut).
#[test]
fn file_actions_offer_nothing_off_a_method() {
    let host = MockHost::install();
    host.add_file("src/main/java/com/acme/mapper/UserMapper.java", GEN_JAVA);
    host.add_file("pom.xml", "<project/>");
    let mut n = Navigator::default();
    let d1 = doc("/project/src/main/java/com/acme/mapper/UserMapper.java", "java", GEN_JAVA);
    assert!(n.file_actions(&d1, Range::new(Position::new(1, 0), Position::new(1, 0))).is_empty(), "on `package`");
    let wide = Range::new(Position::new(3, 4), Position::new(4, 4));
    assert!(n.file_actions(&d1, wide).is_empty(), "a multiline selection");
    let kdoc = doc("/project/src/main/kotlin/UserMapper.kt", "kotlin", "interface UserMapper { fun findById(): User }\n");
    assert!(n.file_actions(&kdoc, Range::new(Position::new(0, 30), Position::new(0, 30))).is_empty());
}

/// `definitionTarget = "java"`: Go to Definition on a mapper method answers
/// nothing from us (the IDE's declaration jump stands), the XML statement
/// moves to Go to Implementation; the XML side's ids → methods are unchanged;
/// the string-call links follow the XML in both modes.
#[test]
fn definition_target_java_moves_the_xml_jump_to_implementation() {
    let host = setup();
    host.set_setting("definitionTarget", "\"java\"");
    let mut n = Navigator::default();
    let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", JAVA);
    // `java`: no XML jump in Definition …
    assert!(n.definition(&java, Position::new(5, 12)).is_empty());
    // … and the XML statement is on Implementation.
    let impl_target = n.implementation(&java, Position::new(5, 12));
    assert_eq!(impl_target.len(), 1);
    assert!(impl_target[0].path.ends_with(".xml"));
    // The XML side is unchanged in both modes: the id jumps to the method.
    let xml_doc = doc("/project/src/main/resources/mapper/UserMapper.xml", "xml", XML);
    assert_eq!(n.definition(&xml_doc, Position::new(2, 16)).len(), 1);
    // On the XML side Implementation mirrors Definition: the statement id's
    // Ctrl+Alt+Click also lands on the method (the statement *is* its
    // implementation, the method its declaration).
    let back = n.implementation(&xml_doc, Position::new(2, 16));
    assert_eq!(back.len(), 1);
    assert!(back[0].path.ends_with(".java"));
    // Gutter arrows keep pointing XML-ward in the `java` mode too.
    assert_eq!(n.line_markers(&java).len(), 2);
    let _ = host;
}

/// The default (`definitionTarget` unset) keeps 0.7.2's behavior: Ctrl+Click
/// straight to the XML, Implementation answers nothing.
#[test]
fn definition_target_defaults_to_xml() {
    let _host = setup();
    let mut n = Navigator::default();
    let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", JAVA);
    assert!(n.definition(&java, Position::new(5, 12)).len() == 1);
    assert!(n.implementation(&java, Position::new(5, 12)).is_empty());
}

// --- startup-window recovery (issue #7): uncertain misses, XML-first flow ----

/// A failed namespace search (the host's file index not ready yet, say) is an
/// *uncertain* miss: it is not cached, so the next editor call retries at once
/// and finds the XML the moment the host can answer — no 30-second dead window.
#[test]
fn an_uncertain_miss_is_not_cached_and_retries_at_once() {
    let host = MockHost::install();
    host.add_file("src/main/java/com/acme/UserMapper.java", JAVA);
    host.add_file("src/main/resources/sql/users.xml", XML);
    let state = std::rc::Rc::new(std::cell::Cell::new(0u8));
    let searches = state.clone();
    host.on_search(move |_, _| {
        // First call fails (index not ready), later ones answer.
        if searches.replace(searches.get() + 1) == 0 {
            return Err(Error::Failed("index not ready".into()));
        }
        let location = Location {
            path: "/project/src/main/resources/sql/users.xml".into(),
            range: Range::new(Position::new(1, 0), Position::new(1, 0)),
        };
        Ok(TextSearch { matches: vec![TextMatch { location, line: String::new() }], limit_hit: false })
    });
    let mut n = Navigator::default();
    let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", JAVA);
    // The first call answers nothing (the search failed)…
    assert!(n.line_markers(&java).is_empty());
    // … but the very next call retries and resolves: nothing was cached.
    let markers = n.line_markers(&java);
    assert_eq!(markers.iter().map(|m| m.line).collect::<Vec<_>>(), [5, 7]);
}

/// A *proven* miss (the search answered `Ok` with no matches) is still cached:
/// a namespace that is really not there does not re-search on every call.
#[test]
fn a_proven_miss_is_cached_within_the_ttl() {
    let host = MockHost::install();
    host.add_file("src/main/java/com/acme/UserMapper.java", JAVA);
    let searches = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = searches.clone();
    host.on_search(move |_, _| {
        count.set(count.get() + 1);
        Ok(TextSearch { matches: Vec::new(), limit_hit: false })
    });
    let mut n = Navigator::default();
    let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", JAVA);
    assert!(n.line_markers(&java).is_empty());
    assert!(n.line_markers(&java).is_empty());
    assert_eq!(searches.get(), 1, "the proven miss is cached: no second search");
}

/// Opening the mapper XML first — the workaround issue #7's reporter found —
/// immediately fixes the Java side: the XML just parsed records its namespace
/// in the index, and the interface resolves without any search at all.
#[test]
fn opening_the_xml_seeds_the_index_for_the_java_side() {
    let host = MockHost::install();
    host.add_file("src/main/java/com/acme/UserMapper.java", JAVA);
    host.add_file("src/main/resources/sql/users.xml", XML);
    // A failing search (the host's index not ready): after the XML was
    // opened, the Java side must resolve from the seeded index alone.
    host.on_search(|_, _| Err(Error::Failed("index not ready".into())));
    let mut n = Navigator::default();
    // The Java side first (the lookup fails): no arrows yet.
    let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", JAVA);
    assert!(n.line_markers(&java).is_empty(), "nothing resolves before the XML was seen");
    // The user opens the mapper XML (differently named, so a file-name glob
    // would not find it either — the record is what carries it).
    let xml = doc("/project/src/main/resources/sql/users.xml", "xml", XML);
    assert_eq!(n.line_markers(&xml).iter().map(|m| m.line).collect::<Vec<_>>(), [1, 2, 3, 5, 6], "lines 3 and 6 are the `#{{…}}` placeholders");
    // Back to the Java tab: the arrows are there now, without a search.
    let markers = n.line_markers(&java);
    assert_eq!(markers.iter().map(|m| m.line).collect::<Vec<_>>(), [5, 7]);
    assert_eq!(markers[0].target.as_ref().unwrap().path, "/project/src/main/resources/sql/users.xml");
    // The refresh the XML opening asked for carries no path: the stale answer
    // sits in the Java editors, and a path-scoped refresh reaches only the
    // editor of that exact file (`lineMarkerGutter.ts` drops the event unless
    // `event.path === ctx.path`). `None` lets every editor of the declared
    // languages re-ask, gated by language and root.
    let refreshes = host.line_marker_refreshes();
    assert!(!refreshes.is_empty(), "opening the XML asked for a marker refresh");
    assert!(refreshes.iter().all(|(_, path)| path.is_none()), "refreshes are not path-scoped");
}

/// The XML-first record *merges* into an existing positive entry (a namespace
/// split over `mapper/` + `mapper/extend/`): opening the extend file adds its
/// path instead of replacing the ones the fresh lookup already found.
#[test]
fn opening_an_extend_xml_merges_into_the_seeded_entry() {
    const MAIN: &str = "<?xml version=\"1.0\"?>\n<mapper namespace=\"com.acme.UserDeptMapper\">\n  <select id=\"selectByPrimaryKey\">SELECT 1</select>\n</mapper>\n";
    const EXTEND: &str = "<?xml version=\"1.0\"?>\n<mapper namespace=\"com.acme.UserDeptMapper\">\n  <select id=\"insertBatch\">INSERT MANY</select>\n</mapper>\n";
    const IFACE: &str = "package com.acme;\n\npublic interface UserDeptMapper {\n    User selectByPrimaryKey(Long id);\n    int insertBatch(@Param(\"list\") java.util.List<User> list);\n}\n";
    let host = MockHost::install();
    host.add_file("src/main/java/com/acme/UserDeptMapper.java", IFACE);
    host.add_file("src/main/resources/mapper/UserDeptMapper.xml", MAIN);
    host.add_file("src/main/resources/mapper/extend/UserDeptMapper.xml", EXTEND);
    host.add_file("pom.xml", "<project/>");
    let mut n = Navigator::default();
    // The Java side resolves the namespace through the file-name glob: both
    // files are found and cached (two paths under one namespace).
    let java = doc("/project/src/main/java/com/acme/UserDeptMapper.java", "java", IFACE);
    assert_eq!(n.line_markers(&java).len(), 2);
    // Opening the extend file again must keep the main file's path (the
    // record merges, it does not replace with a single path).
    let extend = doc("/project/src/main/resources/mapper/extend/UserDeptMapper.xml", "xml", EXTEND);
    let _ = n.line_markers(&extend);
    // The merge is observable through persistence: both paths survive it.
    n.deactivate();
    let mut n = Navigator::default();
    n.activate(&Context::default()).unwrap();
    assert_eq!(n.line_markers(&java).len(), 2, "the seeded entry kept both files");
}

/// A mapper XML created after a namespace was cached as missing drops the
/// negative entries of its project: the next editor call looks the namespace
/// up afresh instead of answering "no" from the cache.
#[test]
fn a_created_xml_drops_the_proven_misses() {
    let host = MockHost::install();
    host.add_file("src/main/java/com/acme/UserMapper.java", JAVA);
    // The file-name glob misses (the XML is named differently), the search
    // answers: a handler like `add_mapper`'s, over the file just created.
    let xml_path = "src/main/resources/sql/users.xml";
    host.on_search(move |query, _| {
        let namespace = query.pattern.split(r#"["']"#).nth(1).unwrap_or_default().replace('\\', "");
        let line = XML.lines().position(|l| l.contains(&format!("namespace=\"{namespace}\"")));
        let matches = line
            .map(|line| TextMatch {
                location: Location {
                    path: format!("/project/{xml_path}"),
                    range: Range::new(Position::new(line as u32, 0), Position::new(line as u32, 0)),
                },
                line: String::new(),
            })
            .into_iter()
            .collect();
        Ok(TextSearch { matches, limit_hit: false })
    });
    let mut n = Navigator::default();
    let java = doc("/project/src/main/java/com/acme/UserMapper.java", "java", JAVA);
    // The namespace is proven missing while the file does not exist (the
    // search `Ok`s with no matches).
    assert!(n.line_markers(&java).is_empty());
    // The user creates the mapper XML (git pull, or the generator).
    host.add_file(xml_path, XML);
    let batch = FilesChanged {
        created: vec![format!("/project/{xml_path}")],
        ..Default::default()
    };
    n.handle_events(
        &[Event::FilesChanged(batch)],
        &host.invocation(),
    );
    // The next call looks the namespace up afresh and resolves it.
    let markers = n.line_markers(&java);
    assert_eq!(markers.iter().map(|m| m.line).collect::<Vec<_>>(), [5, 7]);
    assert_eq!(markers[0].target.as_ref().unwrap().path, "/project/src/main/resources/sql/users.xml");
    // The created XML dropped the misses *and* asked for a marker refresh
    // with no path (the graph side re-indexes the file on its own; the
    // interactive Java editors are the ones holding the stale answer, and a
    // path-scoped refresh cannot reach them).
    let refreshes = host.line_marker_refreshes();
    assert!(!refreshes.is_empty(), "the created XML asked for a marker refresh");
    assert!(refreshes.iter().all(|(_, path)| path.is_none()), "refreshes are not path-scoped");
}
