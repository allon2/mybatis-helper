# What's New

## 0.7.4

- **Convert to camelCase and Copy** — right-click a selected column or field in the editor (a double-click picks one) and pick one of the two *MyBatis Helper* entries from the context menu: **Convert to camelCase and Copy** gives lowerCamelCase, **Convert to UpperCamelCase and Copy** gives Pascal. `PARENT_DEPID`, `parent_depid` or `ParentDeptId` becomes `parentDepid` / `ParentDepid` and lands on the clipboard, ready to paste into a resultMap, entity or service. The words of the selection are split on underscores, dots, spaces and camel humps (`parseXMLString` → `parseXmlString`), stray quotes or delimiters are dropped, and the copied form is shown in a notification. Works in every editor (the SQL of a mapper XML, Java, Kotlin…); a cursor without a selection is told to select a field first.
- **Background indexing no longer exhausts the host's navigation budget** — a service's runtime-typed call sites (`map.get(k)`, `list.add(x)`, `s.isEmpty()` on a `Map`/`List`/`String` local or field) used to publish a `tstmt:` anchor each, keying methods no mapper interface can define. The dead anchors outweighed the real ones five to one (one project: 39,012 dead of 72,663 anchors), pushed the host's project-wide association graph past its budget, and made every later document of an index sweep be skipped with *"navigation association limit reached"* — hundreds of files per session losing all navigation. The background index now publishes typed call anchors only for types that can actually be a project's mapper interface: dotted JDK types and common runtime types publish nothing. Real call sites (the mapper-typed ones) are unaffected. Two wasted multi-round scans of the same file are gone with it: a file's classes were each re-scanned from the top to find their members (a generated Example with inner types re-ran a full declaration scan per inner type), and every typed call site swept all of the file's declarations to find its receiver — both now answer from one scan per file, which together with the anchor flood was the remaining *"exceeded its CPU budget"* shape on very large projects (6,000+ Java files).
- **Overloaded methods no longer jump to each other** — in an interface that is not a mapper (no `@Mapper`, no XML), two same-named overloads used to trade gutter arrows: clicking the arrow on one jumped to the other and back. The cause was the background index's statement key (`stmt:{namespace}.{id}`) naming methods by name alone — overloads share it, and the host resolves a gutter arrow to the key's other definitions. Method arrows now resolve through a new XML-only key (`xstmt:`), so a target is a statement or nothing: an interface that is no mapper draws no arrows at all, a mapper's overloads each point at the XML statement serving their shared id (or none, when the id is missing), and a duplicate statement id in one XML file no longer multiplies the targets either. Go to Definition from a call string still lists every definition, as before.

## 0.7.3

- **Large files no longer crash the plugin** — background indexing over a large service class used to die with *"exceeded its CPU budget (5000000000 fuel per call)"*, then restart and crash again on the same file. The cause was quadratic work: five scanners converted every match's offset to a line/column by rescanning the file from the start each time (the SDK's `position()` is O(n) per call), and the declaration scanners re-swept every collected declaration on every `}` to back-fill block close-lines. Each scan now walks the file once (the plugin's own incremental converter), and each `}` back-fills only the declarations scoped to its own block — one linear pass overall, with ranges byte-identical to before (guarded by tests that check them against the SDK's answers on a 400-method class).

## 0.7.2

- **Typed call navigation** — `userMapper.findById(id)` in an ordinary class (a service) jumps straight to the `<select id="findById">` in the mapper XML: a gutter arrow on the call line and Go to Definition on the method name, no detour through `Mapper.java`. The receiver's declared type in the same file (`private UserMapper userMapper;` — field, constructor/`@Autowired` parameter or local) names the interface; Java and Kotlin services both work. Like MybatisX, but without leaving the service.
- **Robust scans** — the Java/Kotlin scanners (type declarations, class members, typed-call sites and their declarations) step whole UTF-8 characters, so a legal non-ASCII identifier (`int 计数;`, `val mapper: 用户映射`) no longer aborts background indexing; and a receiver's declaration is resolved in its lexical scope — two methods with a same-named mapper parameter (`users(UserMapper mapper)` / `audits(AuditMapper mapper)`) each jump to their own mapper's XML instead of both to the first.
- **Type navigation** — `resultType`/`parameterType` on statements, `type` on resultMaps and `javaType`/`ofType` on nested mappings jump to the Java class's declaration, in the editor and from the background index. A fully qualified name resolves to its exact class; a bare name (`resultType="User"`) matches every same-named class, like MyBatis aliases. JDK/runtime classes (`java.util.HashMap`, `kotlin.*`, …) have no project source to jump to, so they link nowhere — without spending the lookup budget a following project class still needs.
- **Property navigation** — `property="…"` on `<id>`/`<result>`/`<association>`/`<collection>` jumps to the field or getter of the class the enclosing `type=`/`ofType=`/`parameterType` named; a getter counts as the field it returns.
- **Nested statement calls** — `<association select="…">` / `<collection select="…">` jump to the named statement: a bare id within this namespace, a dotted one in another mapper's.
- **OGNL navigation** — the first identifier of `<if test>` / `<when test>` / `<bind value>` / `<foreach collection>` jumps to the parameter type's property (`user.age > 18` links `user`); string literals and `@Class@method` static references link nowhere.
- **One namespace, several XMLs** — a namespace split over `mapper/Foo.xml` plus hand-written `mapper/extend/Foo.xml` (the common generator layout) now resolves whole: interface methods get arrows into *both* files, each pointing at the file that really defines the id; statement calls, `resultMap=`/`select=` references and Search Everywhere list statements across all of the namespace's files too. Before, only the first file found was kept, so the extend file's statements had no arrows.

## 0.7.1

- **Kotlin mapper interfaces** — gutter arrows and Go to Definition now work when the mapper interface is written in Kotlin: methods link to the XML statements, the XML's namespace and statement ids jump back to the Kotlin declaration, and `#{…}` completion in the XML sees the Kotlin parameters (including `@Param("…")`). Interfaces in files named unlike the interface are found by a project search, and the background index covers `.kt` files too.

## 0.7.0

- **Search Everywhere** — type `namespace.id` (e.g. `com.acme.UserMapper.findById`) into the search box to jump straight to the statement's position in the mapper XML. The plugin adds its own **MyBatis Statements** tab, so its results stay out of the All tab.
- A bare id (`findById`) matches by prefix across the project's namespaces, and a namespace with a trailing dot (`com.acme.UserMapper.`) lists all of its statements. Ids match case-insensitively, exact matches first.

## 0.6.1

- Bilingual description and release notes (English + Simplified Chinese), now as Markdown files.
- Author: allon2.

## 0.6.0

- **Background full-project indexing** — every mapper XML, mapper interface and statement call gets its gutter arrow and Go to Definition from the host's index, so nothing waits on an interactive call anymore, and the editor tells when indexing is still running.
- 0.5.2 — statement calls in a class calling one mapper many times no longer outlast the editor call's deadline: the mapper XML is read and parsed once per call instead of once per call site, and each namespace is resolved once. Gutter arrows no longer go missing on such files. The namespace→XML index also survives an IDE restart without an intervening save, and a changed mapper XML is re-parsed.
- 0.5.1 — the namespace→XML index is persisted to the plugin's storage when projects are switched or the IDE exits cleanly, and restored on the next start, so large projects no longer rescan at every open.
- 0.5.0 — statement calls by name in ordinary classes (`session.selectList("ns.id")`) get gutter arrows and Go to Definition; call methods and receiver classes (e.g. `org.mybatis.spring.SqlSessionTemplate`) are configurable in the settings.
- 0.4.2 — the XML named like the mapper interface is found by its file name, and a found XML is kept, so gutter arrows no longer go missing in large projects.
- 0.4.1 — the XML for a mapper interface is found by a search, so gutter arrows no longer time out on projects with many XML files.
- 0.4.0 — result maps: `@ResultMap` navigates to `@Results(id)` / XML `resultMap` and completes ids; `resultMap=` in XML jumps too.
- 0.3.0 — annotation SQL: `#{…}` / `${…}` in `@Select` / `@Insert` / `@Update` / `@Delete` navigates to `@Param` / parameters and completes them; pure-annotation mappers need no XML.
- 0.2.0 — namespace, `resultMap`/`extends` and `sql`/`include` navigation, refid completion.
- 0.1.0 — first release: navigation both ways, line markers, id and parameter completion.
