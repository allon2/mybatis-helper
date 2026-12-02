# 更新日志

## 0.7.1

- **Kotlin mapper 接口** — mapper 接口用 Kotlin 编写时,行号槽箭头与 Go to Definition 同样可用:方法跳到 XML 语句,XML 的命名空间与语句 id 跳回 Kotlin 声明,XML 里的 `#{…}` 补全也能看到 Kotlin 参数(含 `@Param("…")`)。与接口不同名的文件通过项目搜索查找,后台索引同样覆盖 `.kt` 文件。

## 0.7.0

- **搜索框定位语句** — 在搜索框输入 `命名空间.id`(如 `com.acme.UserMapper.findById`),直接跳到该语句在 mapper XML 中的位置。插件提供独立的 **MyBatis Statements** 标签页,结果不会混进 All 页。
- 只输 id(`findById`)时按前缀匹配项目里的各个命名空间;命名空间后加一个点(`com.acme.UserMapper.`)则列出它的全部语句。id 匹配不区分大小写,精确匹配排在前面。

## 0.6.1

- 插件说明与更新日志改为 Markdown 文件,并提供中英双语(英文 + 简体中文)。
- 作者:allon2。

## 0.6.0

- **全项目后台索引** — 每个 mapper XML、mapper 接口和语句调用都从宿主索引获得行号槽箭头与 Go to Definition,不再等待交互式调用,编辑器会提示索引进行中。
- 0.5.2 — 同一 mapper 的多次语句调用不再超出编辑器调用时限:每次调用只读取并解析一次 mapper XML,每个命名空间只解析一次,此类文件的行号槽箭头不再丢失;命名空间→XML 索引在 IDE 未保存重启后仍然有效,变更的 mapper XML 会被重新解析。
- 0.5.1 — 命名空间→XML 索引在切换项目或 IDE 正常退出时持久化,下次启动恢复,大项目不再每次打开都重新扫描。
- 0.5.0 — 普通类中的按名语句调用(`session.selectList("ns.id")`)获得行号槽箭头与 Go to Definition;调用方法与接收者类(如 `org.mybatis.spring.SqlSessionTemplate`)可在设置中配置。
- 0.4.2 — 与 mapper 接口同名的 XML 按文件名查找并保留,大项目中行号槽箭头不再丢失。
- 0.4.1 — mapper 接口对应的 XML 通过搜索查找,多 XML 项目的行号槽箭头不再超时。
- 0.4.0 — 结果映射:`@ResultMap` 跳到 `@Results(id)` / XML `resultMap` 并支持 id 补全;XML 中的 `resultMap=` 也能跳转。
- 0.3.0 — 注解 SQL:`@Select` / `@Insert` / `@Update` / `@Delete` 中的 `#{…}` / `${…}` 跳到 `@Param` / 参数并支持补全,纯注解 mapper 不需要 XML。
- 0.2.0 — 命名空间、`resultMap`/`extends` 与 `sql`/`include` 跳转,refid 补全。
- 0.1.0 — 首个版本:双向跳转、行号标记、id 与参数补全。
