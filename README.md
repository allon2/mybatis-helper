# MyBatis Helper

[![OpenIDEA](https://img.shields.io/badge/OpenIDEA-%5E1.4-blue)](https://github.com/l0ng-ai/openidea)

A [MyBatis](https://mybatis.org/mybatis-3/) framework plugin for [OpenIDEA](https://github.com/l0ng-ai/openidea) (`id: mybatis-helper`): jump between mapper interfaces and their XML, result maps, sql fragments and statement calls — with gutter arrows and Go to Definition — and get completion for statement ids, `<sql>` ids and `#{parameters}`.

English · <a href="README.zh-CN.md">简体中文</a>

## Features

- **Mapper ↔ XML navigation** — a mapper interface (`com.acme.UserMapper`) and the XML with `<mapper namespace="com.acme.UserMapper">` point at each other: gutter arrows and Go to Definition on the namespace, methods and statement ids.
- **Result maps** — `@ResultMap` navigates to `@Results(id)` / XML `<resultMap>`, and `resultMap=` / `extends` in XML jump too.
- **Sql fragments** — `<include refid="…">` navigates to `<sql id>`, with refid completion.
- **Annotation SQL** — `#{…}` / `${…}` in `@Select` / `@Insert` / `@Update` / `@Delete` navigates to `@Param` / parameters and completes them; pure-annotation mappers need no XML.
- **Statement calls by name** — in ordinary classes (`getSqlSession().selectList("com.acme.UserMapper.findById", params)`) the string literal jumps to the XML statement's `id` and gets a gutter arrow. Call methods and receiver classes are configurable in settings.
- **Background full-project indexing** — every mapper XML, mapper interface and statement call string in the project is indexed in the background by the host's document indexers, so navigation answers from the in-memory graph without waiting on an interactive call, and the editor shows indexing progress.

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
| `callClasses` | `SqlSessionTemplate`, `SqlSession`, `SqlSessionFactory` | Classes (or simple names) a call must be made on to count |

## License

Apache-2.0
