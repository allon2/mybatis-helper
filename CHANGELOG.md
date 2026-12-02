# What's New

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
