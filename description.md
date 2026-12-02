MyBatis Helper — mapper navigation and completion for OpenIDEA.

- **Mapper ↔ XML navigation** — a mapper interface (`com.acme.UserMapper`) and the XML with `<mapper namespace="com.acme.UserMapper">` point at each other: gutter arrows and Go to Definition on the namespace, methods and statement ids. The interface may be written in Java or Kotlin.
- **Result maps** — `@ResultMap` navigates to `@Results(id)` / XML `<resultMap>`, and `resultMap=` / `extends` in XML jump too.
- **Sql fragments** — `<include refid="…">` navigates to `<sql id>`, with refid completion.
- **Annotation SQL** — `#{…}` / `${…}` in `@Select` / `@Insert` / `@Update` / `@Delete` navigates to `@Param` / parameters and completes them; pure-annotation mappers need no XML.
- **Statement calls by name** — in ordinary classes (`getSqlSession().selectList("com.acme.UserMapper.findById", params)`) the string literal jumps to the XML statement's `id` and gets a gutter arrow. Call methods and receiver classes are configurable in settings.
- **Search Everywhere** — type `namespace.id` (e.g. `com.acme.UserMapper.findById`) into the search box to jump straight to the statement's position in the mapper XML. The plugin adds its own **MyBatis Statements** tab; a bare id (`findById`) matches by prefix across the project's namespaces, and a namespace with a trailing dot lists all of its statements.
- **Background full-project indexing** — every mapper XML, mapper interface and statement call string in the project is indexed in the background by the host's document indexers, so navigation answers from the in-memory graph without waiting on an interactive call, and the editor shows indexing progress.
- **Cross-module lookup** — when the mapper XML and its callers live in different module roots of a workspace, the plugin keeps looking in the other open projects (by file name first, then by a `namespace` search); the background sweep can be cancelled at any time.
- **Persisted index** — the namespace→XML index is written to the plugin's storage when projects are switched or the IDE exits cleanly and restored on the next start; every entry is re-proven by reading the XML, so a moved or deleted mapper heals on its own.

Requires OpenIDEA with plugin API 1.18 or later.
