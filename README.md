# MyBatis Helper

[![OpenIDEA](https://img.shields.io/badge/OpenIDEA-%5E1.4-blue)](https://github.com/l0ng-ai/openidea)

[OpenIDEA](https://github.com/l0ng-ai/openidea) 的 [MyBatis](https://mybatis.org/mybatis-3/) 框架插件(插件 id:`allon2.mybatis-helper`):在 mapper 接口与对应的 XML、resultMap、sql 片段、语句调用之间互相跳转(行号槽箭头 + Go to Definition),并补全语句 id、`<sql>` id 和 `#{参数}`。

简体中文 · <a href="README.en.md">English</a>

## 功能

- **Mapper ↔ XML 双向跳转** — mapper 接口(`com.acme.UserMapper`)与 `<mapper namespace="com.acme.UserMapper">` 的 XML 互相指向:命名空间、方法、语句 id 上都有行号槽箭头和 Go to Definition。
- **结果映射** — `@ResultMap` 跳到 `@Results(id)` 或 XML `<resultMap>`;XML 里的 `resultMap=` / `extends` 也能跳。
- **sql 片段** — `<include refid="…">` 跳到 `<sql id>`,并支持 refid 补全。
- **注解 SQL** — `@Select` / `@Insert` / `@Update` / `@Delete` 里的 `#{…}` / `${…}` 跳到 `@Param` / 方法参数并支持补全;纯注解 mapper 不需要 XML。
- **按名调用语句** — 普通类里按名调用语句(如 `getSqlSession().selectList("com.acme.UserMapper.findById", params)`),字符串字面量跳到 XML 语句的 `id` 并显示行号槽箭头。调用的方法名和接收者类可在设置中配置。
- **后台全量索引** — 项目里的每个 mapper XML、mapper 接口和语句调用字符串都由宿主的 document indexers 在后台建立索引,跳转直接从内存图返回,不再等待交互式调用;编辑器会显示索引进度。

## 安装

构建插件并安装到 OpenIDEA:

```sh
cargo test                                   # 逻辑测试(SDK mock host)
cargo build --release --target wasm32-wasip2 # → dist/plugin.wasm
openidea-plugin check .                      # 与 IDE 安装时相同的校验
```

或通过 link 直接加载本目录:

```sh
openidea-plugin link .
```

## 设置

| 设置 | 默认值 | 说明 |
|---|---|---|
| `callMethods` | `selectList`、`selectMap`、`selectOne`、`select`、`insert`、`update`、`delete` | 首个字符串参数被当作语句引用的方法名 |
| `callClasses` | `SqlSessionTemplate`、`SqlSession`、`SqlSessionFactory` | 调用所在接收者需匹配的类(或简单名) |

## 许可

Apache-2.0
