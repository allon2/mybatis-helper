# MyBatis Helper

[![OpenIDEA](https://img.shields.io/badge/OpenIDEA-%5E1.4-blue)](https://github.com/l0ng-ai/openidea)

A [MyBatis](https://mybatis.org/mybatis-3/) framework plugin for [OpenIDEA](https://github.com/l0ng-ai/openidea) (`id: allon2.mybatis-helper`, by allon2): jump between MyBatis mapper interfaces and their XML statements, result maps, sql/include fragments, namespaces or annotation SQL — with gutter arrows and Go to Definition — get completion for statement ids, `<sql>` ids and `#{parameters}`, and navigate statement calls by name (`session.selectList("ns.id")`) in ordinary classes.

[简体中文](README.md) · English

## Language support

| Language | Scope |
|---|---|
| Java | mapper interface navigation, annotation SQL (`#{…}`/`${…}`) navigation and completion, `@ResultMap`, statement calls by name, typed calls straight to the XML, statement id completion |
| Kotlin | mapper interface navigation (gutter arrows + Go to Definition, since 0.7.1), typed calls straight to the XML |
| XML | mapper XML: navigation and id completion for statements, resultMaps and `<sql>`/`<include>`, `#{parameter}` completion |

## Features

- **Mapper ↔ XML navigation** — a mapper interface (`com.acme.UserMapper`) and the XML with `<mapper namespace="com.acme.UserMapper">` point at each other: gutter arrows and Go to Definition on the namespace, methods and statement ids. The interface may be written in Java or Kotlin.
- **Generate XML statement (Alt+Enter)** — on a mapper method without an XML statement, *Show Context Actions* offers *Generate XML statement*: the skeleton is appended to the namespace's XML (before `</mapper>`, at the file's own indentation), or — when the namespace has no file — a fresh standard-layout `src/main/resources/mapper/<Interface>.xml` is created (DOCTYPE + namespace + every missing method) and opened. `resultType`/`parameterType` and the `#{…}` placeholders are read off the signature (an `int insert(…)` stays `<insert>`, a single-parameter insert carries `parameterType`, dotted types shorten to their simple name). One action fills all missing methods as one undoable workspace edit. Java interfaces in this release; Kotlin follows.
- **Typed calls, straight to the XML** — in a service, `userMapper.findById(id)` jumps from the method name straight to the XML statement's `id` (gutter arrow + Go to Definition), like MybatisX and without the detour through `Mapper.java`. The receiver's declared type in the same file (a field, parameter or local) names the interface; Java and Kotlin services both work. Prefer the IDE's default? The *Ctrl+Click target* setting (`definitionTarget`) switches the jump to the mapper method's declaration and puts the XML statement on Go to Implementation (`Ctrl+Alt+Click`), with the XML side's statement id jumping back to the method. Gutter arrows point at the XML statement in either mode.
- **Inside the XML** — `resultType`/`parameterType`/`type`/`javaType`/`ofType` jump to the Java class, `property="…"` jumps to the field or getter of the class the enclosing tag named, `<association select>`/`<collection select>` jump to the other statement, and the first identifier of an OGNL expression (`<if test>`, `<foreach collection>`) jumps to the parameter's property. JDK/runtime classes (`java.util.HashMap`) have no project source and link nowhere.
- **Result maps** — `@ResultMap` navigates to `@Results(id)` / XML `<resultMap>`, and `resultMap=` / `extends` in XML jump too.
- **Sql fragments** — `<include refid="…">` navigates to `<sql id>`, with refid completion.
- **Annotation SQL** — `#{…}` / `${…}` in `@Select` / `@Insert` / `@Update` / `@Delete` navigates to `@Param` / parameters and completes them; pure-annotation mappers need no XML.
- **Statement calls by name** — in ordinary classes (`getSqlSession().selectList("com.acme.UserMapper.findById", params)`) the string literal jumps to the XML statement's `id` and gets a gutter arrow. Call methods and receiver classes are configurable in settings.
- **Search Everywhere** — type `namespace.id` (e.g. `com.acme.UserMapper.findById`) into the search box to jump straight to the statement's position in the mapper XML. The plugin adds its own **MyBatis Statements** tab; a bare id (`findById`) matches by prefix across the project's namespaces, and a namespace with a trailing dot lists all of its statements.
- **Convert to camelCase and Copy** — select a column or field in a mapper XML (a double-click picks one), right-click, and use one of the two *MyBatis Helper* entries: **Convert to camelCase and Copy** (`PARENT_DEPID` → `parentDepid`) or **Convert to UpperCamelCase and Copy** (`ParentDepid`); the result lands on the clipboard, ready to paste into a resultMap, entity or service. The selection is split on underscores, dots, spaces and camel humps, and stray quotes or delimiters are dropped. The context-menu entries appear in XML files only (elsewhere the commands stay available from Find Action); Chinese UI titles are included.
- **Wrap in CDATA** — select a SQL fragment in a mapper XML (one holding `<`, `<=`, `&&` — characters XML would read as markup), right-click, and pick *MyBatis Helper → Wrap in CDATA*: the selection is wrapped in `<![CDATA[…]]>` in place, one undoable change. Re-running on wrapped text does not nest the markers; a selection containing `]]>` (which a CDATA section cannot hold) is refused with a notification; a cursor without a selection is told to select text first; several selections wrap the one the menu was opened on. The context-menu entry appears in XML files only.
- **Background full-project indexing** — every mapper XML, mapper interface and statement call string in the project is indexed in the background by the host's document indexers, so navigation answers from the in-memory graph without waiting on an interactive call, and the editor shows indexing progress. Until the index is done, interfaces opened meanwhile resolve through the interactive fallback: a failed lookup (the host's file index not ready yet) is not cached and retries on the next call, and a mapper XML just opened records itself in the index for the Java side to hit.
- **Cross-module lookup** — when the mapper XML and its callers live in different module roots of a workspace, the plugin keeps looking in the other open projects (by file name first, then by a `namespace` search); the background sweep can be cancelled at any time.
- **One namespace, several XMLs** — a namespace split over `mapper/Foo.xml` plus hand-written `mapper/extend/Foo.xml` (the common generator layout) resolves whole: interface methods get arrows into both files, and statement calls and Search Everywhere cover all of them.
- **Persisted index** — the namespace→XML index is written to the plugin's storage when projects are switched or the IDE exits cleanly and restored on the next start; every entry is re-proven by reading the XML, so a moved or deleted mapper heals on its own; a proven miss is cached for 8 seconds only, and a created or changed XML drops the cached misses at once.

## Install

Build the plugin and install it in OpenIDEA:

```sh
cargo test                                   # logic, against the SDK's mock host
cargo build --release --target wasm32-wasip2 # → dist/plugin.wasm
openidea-plugin check .                      # validate as the IDE would
```

or link the folder into the IDE's plugins directory:

```sh
openidea-plugin link .
```

## Settings

| Setting | Default | Description |
|---|---|---|
| `callMethods` | `selectList`, `selectMap`, `selectOne`, `select`, `insert`, `update`, `delete` | Method names whose first string argument is a statement reference |
| `callClasses` | `SqlSessionTemplate`, `SqlSession`, `SqlSessionFactory` | Classes (or simple names) a call must be made on to count; clear the list to match any receiver by method name alone |
| `definitionTarget` | `xml` | Where Ctrl+Click (Go to Definition) goes on a mapper method or typed call: `xml` jumps straight to the XML statement; `java` jumps to the mapper method's declaration, with the XML statement on Go to Implementation (`Ctrl+Alt+Click`) |

## Changelog (summary)

- **0.7.43** — arrows come back sooner after an IDE start (issue #7): a failed or cancelled namespace lookup is not cached and retries on the next call, a proven miss is cached 8 seconds instead of 30, and a created or changed XML drops the cached misses at once; opening the mapper XML records it in the index, so the Java side that missed it gets its arrows on the next call, persisted with the index; namespace lookups write debug-level log lines. Built for plugin API 1.26, requires OpenIDEA 0.1.63+ (the refresh calls carry no path, so the Java tabs recover at once).
- **0.7.42** — generate XML statement from Alt+Enter: on a mapper method without an XML statement, Show Context Actions offers *Generate XML statement* — the signature-derived skeleton (resultType/parameterType, `#{…}` placeholders) is appended to the namespace's XML, or a fresh mapper XML is created and opened; one undoable workspace edit fills all missing methods (Java interfaces, Kotlin follows); a new `definitionTarget` setting switches Ctrl+Click between the XML statement (the default) and the mapper method's declaration, with the other jump on Ctrl+Alt+Click (Go to Implementation); the *MyBatis Helper* context submenu appears in XML files only; wrap in CDATA: right-click a selected SQL fragment and it is wrapped in `<![CDATA[…]]>` in place (one undoable edit).
- **0.7.4** — Convert to camelCase and Copy: right-click a selected column/field and the camel form lands on the clipboard (Chinese menu titles included); background indexing no longer exhausts the host's navigation budget (runtime-typed call sites publish nothing; member/declaration scans are single-pass); overloaded methods no longer jump to each other (method arrows resolve through an XML-only `xstmt:` key).
- **0.7.2** — typed calls straight to the XML: `userMapper.findById(id)` in a service jumps to the statement id without the detour through Mapper.java; inside the XML: types (`resultType`/`type`/`ofType`/`javaType`) jump to the class, `property=` jumps to the field or getter, nested `select=` jumps to the statement, and an OGNL expression's first identifier jumps to the parameter's property; a namespace split over several XMLs (mapper/ + extend/) resolves whole.
- **0.7.1** — Kotlin mapper interfaces: gutter arrows and Go to Definition work when the interface is written in Kotlin, in the editor and from the background index.
- **0.7.0** — Search Everywhere: type `namespace.id` to jump straight to the statement in the mapper XML, on its own **MyBatis Statements** tab.
- **0.6.0** — the whole project is indexed in the background: every mapper XML, mapper interface and statement call gets its gutter arrow and Go to Definition from the host's index, and the editor shows indexing progress.
- **0.5.2 / 0.5.1** — a class calling one mapper many times parses that XML once; the namespace→XML index is persisted on project switch and on a clean exit, and restored on the next start.
- **0.5.0** — statement calls by name in ordinary classes get navigation and gutter arrows; call methods and receiver classes are configurable.
- **0.4.0 / 0.3.0** — result maps (`@ResultMap` ↔ `<resultMap>`); `#{…}`/`${…}` in annotation SQL navigate and complete.
- **0.2.0 / 0.1.0** — namespace, resultMap/extends and sql/include navigation with refid completion; first release.

The full list is in the plugin's change notes.

## License

Copyright 2026 allon2. Licensed under [Apache-2.0](LICENSE); the full license
text ships in the package (`LICENSE`) and applies to every distributed
release archive. Built on the OpenIDEA Plugin SDK (openidea-plugin,
Apache-2.0, © the OpenIDEA contributors), compiled into `dist/plugin.wasm`;
see `NOTICE` for attribution.
