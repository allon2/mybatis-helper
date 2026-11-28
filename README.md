# MyBatis Helper / MyBatis 助手

[![OpenIDEA](https://img.shields.io/badge/OpenIDEA-%5E1.4-blue)](https://github.com/l0ng-ai/openidea)

A [MyBatis](https://mybatis.org/mybatis-3/) framework plugin for [OpenIDEA](https://github.com/l0ng-ai/openidea) (`id: mybatis-helper`): jump between mapper interfaces and their XML, result maps, sql fragments and statement calls — with gutter arrows and Go to Definition — and get completion for statement ids, `<sql>` ids and `#{parameters}`.

[OpenIDEA](https://github.com/l0ng-ai/openidea) 的 MyBatis 框架插件(插件 id:`mybatis-helper`):在 mapper 接口与对应的 XML、resultMap、sql 片段、语句调用之间互相跳转(行号槽箭头 + Go to Definition),并补全语句 id、`<sql>` id 和 `#{参数}`。

## Features / 功能

- **Mapper ↔ XML navigation / 双向跳转** — a mapper interface (`com.acme.UserMapper`) and the XML with `<mapper namespace="com.acme.UserMapper">` point at each other: gutter arrows and Go to Definition on the namespace, methods and statement ids.
  mapper 接口(`com.acme.UserMapper`)与 `<mapper namespace="com.acme.UserMapper">` 的 XML 互相指向:命名空间、方法、语句 id 上都有行号槽箭头和 Go to Definition。
- **Result maps / 结果映射** — `@ResultMap` navigates to `@Results(id)` / XML `<resultMap>`, and `resultMap=` / `extends` in XML jump too.
  `@ResultMap` 跳到 `@Results(id)` 或 XML `<resultMap>`;XML 里的 `resultMap=` / `extends` 也能跳。
- **Sql fragments / sql 片段** — `<include refid="…">` navigates to `<sql id>`, with refid completion.
  `<include refid="…">` 跳到 `<sql id>`,并支持 refid 补全。
- **Annotation SQL / 注解 SQL** — `#{…}` / `${…}` in `@Select` / `@Insert` / `@Update` / `@Delete` navigates to `@Param` / parameters and completes them; pure-annotation mappers need no XML.
  注解 SQL 里的 `#{…}` / `${…}` 跳到 `@Param` / 方法参数并支持补全;纯注解 mapper 不需要 XML。
- **Statement calls by name / 按名调用语句** — in ordinary classes (`getSqlSession().selectList("com.acme.UserMapper.findById", params)`) the string literal jumps to the XML statement's `id` and gets a gutter arrow. Call methods and receiver classes are configurable in settings.
  普通类里按名调用语句(如 `getSqlSession().selectList("com.acme.UserMapper.findById", params)`),字符串字面量跳到 XML 语句的 `id` 并显示行号槽箭头。调用的方法名和接收者类可在设置中配置。
- **Background full-project indexing / 后台全量索引** — every mapper XML, mapper interface and statement call string in the project is indexed in the background by the host's document indexers, so navigation answers from the in-memory graph without waiting on an interactive call, and the editor shows indexing progress.
  项目里的每个 mapper XML、mapper 接口和语句调用字符串都由宿主的 document indexers 在后台建立索引,跳转直接从内存图返回,不再等待交互式调用;编辑器会显示索引进度。

## Install / 安装

Build the plugin and install it in OpenIDEA:

```sh
cargo test                                   # logic, against the SDK's mock host
cargo build --release --target wasm32-wasip2 # → dist/plugin.wasm
openidea-plugin check .                      # validate as the IDE would
```

or link the folder into the IDE's plugins directory:

or 通过 link 直接加载本目录:

```sh
openidea-plugin link .
```

## Settings / 设置

| Setting | Default | Description |
|---|---|---|
| `callMethods` | `selectList`, `selectMap`, `selectOne`, `select`, `insert`, `update`, `delete` | Method names whose first string argument is treated as a statement reference / 首个字符串参数被当作语句引用的方法名 |
| `callClasses` | `SqlSessionTemplate`, `SqlSession`, `SqlSessionFactory` | Classes (or simple names) a call must be made on to count / 调用所在接收者需匹配的类(或简单名) |

## License / 许可

Apache-2.0
