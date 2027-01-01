# MyBatis Helper

[![OpenIDEA](https://img.shields.io/badge/OpenIDEA-%5E1.4-blue)](https://github.com/l0ng-ai/openidea)

[OpenIDEA](https://github.com/l0ng-ai/openidea) 的 [MyBatis](https://mybatis.org/mybatis-3/) 框架插件(插件 id:`allon2.mybatis-helper`,作者 allon2):在 MyBatis mapper 接口与其 XML 语句、resultMap、sql/include 片段、命名空间或注解 SQL 之间互相跳转(行号槽箭头 + Go to Definition),补全语句 id、`<sql>` id 和 `#{参数}`,并支持普通类中按名调用的语句跳转(`session.selectList("ns.id")`)。

简体中文 · <a href="README.en.md">English</a>

## 语言支持

| 语言 | 支持范围 |
|---|---|
| Java | mapper 接口跳转、注解 SQL(`#{…}`/`${…}`)跳转与补全、`@ResultMap`、按名语句调用、类型化调用直达 XML、补全语句 id |
| Kotlin | mapper 接口跳转(行号槽箭头 + Go to Definition,0.7.1 起)、类型化调用直达 XML |
| XML | mapper XML:语句、resultMap、`<sql>`/`<include>` 的跳转与 id 补全,`#{参数}` 补全 |

## 功能

- **Mapper ↔ XML 双向跳转** — mapper 接口(`com.acme.UserMapper`)与 `<mapper namespace="com.acme.UserMapper">` 的 XML 互相指向:命名空间、方法、语句 id 上都有行号槽箭头和 Go to Definition。接口可以用 Java 或 Kotlin 编写。
- **Alt+Enter 生成 XML 语句** — mapper 方法没有对应 XML 语句时,光标放在方法上按 Alt+Enter(显示上下文操作),选择 *Generate XML statement*:语句骨架追加到 namespace 解析到的 XML(`</mapper>` 之前,按文件自身缩进);namespace 连文件都没有时新建标准布局的 `src/main/resources/mapper/<接口名>.xml`(DOCTYPE + namespace + 全部缺失方法的语句)并打开。`resultType`/`parameterType` 与 `#{…}` 占位符按方法签名生成(`int insert(…)` 仍是 `<insert>`,单参数 insert 带 `parameterType`,点分类型取简单名)。一次操作补齐全部缺失方法,一个可撤销的 workspace edit。本版支持 Java 接口,Kotlin 随后。
- **类型化调用直达 XML** — Service 里写 `userMapper.findById(id)` 时,方法名直接跳到 XML 语句的 `id`(行号槽箭头 + Go to Definition),与 MybatisX 相同、不必绕道 `Mapper.java`。接收者的声明类型写在同一文件里(字段、参数或局部变量),Java 与 Kotlin 都支持。更习惯 IDE 原生行为?设置里的 *Ctrl+Click target*(`definitionTarget`)可切换:选 `java` 后 Ctrl+点击跳 mapper 方法声明,XML 语句放到 Go to Implementation(`Ctrl+Alt+点击`)上,XML 侧的语句 id 用 Ctrl+Alt+点击跳回 mapper 方法。两种模式下行号槽箭头都指向 XML 语句。
- **XML 内部跳转** — `resultType`/`parameterType`/`type`/`javaType`/`ofType` 跳到 Java 类,`property="…"` 跳到字段或 getter,`<association select>`/`<collection select>` 跳到另一条语句,OGNL 表达式的首个标识符(`<if test>`、`<foreach collection>`)跳到参数的属性,语句体里的 `#{…}`/`${…}` 跳到 `@Param`/方法参数,点路径 `#{user.name}` 跳到参数类型的字段。JDK/运行时类(`java.util.HashMap`)在项目里没有源码,不产生链接。
- **结果映射** — `@ResultMap` 跳到 `@Results(id)` 或 XML `<resultMap>`;XML 里的 `resultMap=` / `extends` 也能跳。
- **sql 片段** — `<include refid="…">` 跳到 `<sql id>`,并支持 refid 补全。
- **注解 SQL** — `@Select` / `@Insert` / `@Update` / `@Delete` 里的 `#{…}` / `${…}` 跳到 `@Param` / 方法参数并支持补全;纯注解 mapper 不需要 XML。
- **按名调用语句** — 普通类里按名调用语句(如 `getSqlSession().selectList("com.acme.UserMapper.findById", params)`),字符串字面量跳到 XML 语句的 `id` 并显示行号槽箭头。调用的方法名和接收者类可在设置中配置。
- **搜索框定位语句** — 在搜索框输入 `命名空间.id`(如 `com.acme.UserMapper.findById`),直接跳到该语句在 mapper XML 中的位置。插件提供独立的 **MyBatis Statements** 标签页;只输 id(`findById`)时按前缀匹配项目里的各个命名空间,命名空间后加一个点则列出它的全部语句。
- **转换为驼峰并复制** — 在 mapper XML 里选中一个列名或字段(双击即可选中)后右键,*MyBatis 助手* 子菜单里有两项:**转换为小驼峰并复制**(`PARENT_DEPID` → `parentDepid`)和**转换为大驼峰并复制**(`ParentDepid`),结果进剪贴板,可直接粘贴进 resultMap、实体类或 Service。选中文本按下划线、点号、空格和驼峰大写切词,混入的引号等杂散分隔符会被丢弃;右键菜单条目只在 XML 文件里出现(其他文件可用 Find Action 运行命令)。
- **包裹为 CDATA** — 在 mapper XML 里选中一段 SQL(常含 `<`、`<=`、`&&` 等 XML 会当作标记的字符)后右键,*MyBatis 助手 → 包裹为 CDATA*:选区原位包上 `<![CDATA[…]]>`,一次可撤销的编辑。对已包裹的文本再跑一次不会嵌套定界符;含 `]]>` 的选区(CDATA 段无法容纳该序列)会被拒绝并提示;只有光标没有选区时会提示先选中文字;多个选区只包裹右键所在的那一个。右键菜单条目只在 XML 文件里出现。
- **后台全量索引** — 项目里的每个 mapper XML、mapper 接口和语句调用字符串都由宿主的 document indexers 在后台建立索引,跳转直接从内存图返回,不再等待交互式调用;编辑器会显示索引进度。索引完成前打开的 mapper 接口由交互式兜底解析:失败的查找(宿主索引未就绪)不入缓存、下次调用立即重试,打开过的 mapper XML 会把自身登记进索引供 Java 侧直接命中。
- **跨模块查找** — 工作区里 mapper XML 与调用方不在同一模块根目录时,插件会在其他打开的项目中继续查找(优先按文件名,再按 `namespace` 搜索),后台扫描可随时取消。
- **一个命名空间多个 XML** — 命名空间拆成 `mapper/Foo.xml` 加手写的 `mapper/extend/Foo.xml`(generator 的常见落地方式)时按整体解析:接口方法在两个文件里都有箭头,语句调用与搜索框定位也覆盖全部文件。
- **索引持久化** — 命名空间→XML 的索引在切换项目或 IDE 正常退出时写入插件存储,下次启动直接恢复;每次使用前会重新读取 XML 校验,文件移动或删除会自动失效;查实的"没有"只缓存 8 秒,XML 新建或变更立即清除。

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
| `callClasses` | `SqlSessionTemplate`、`SqlSession`、`SqlSessionFactory` | 调用所在接收者需匹配的类(或简单名);清空列表则仅按方法名匹配任意接收者 |
| `definitionTarget` | `xml` | Ctrl+点击(Go to Definition)在 mapper 方法或类型化调用上的去向:`xml` 直接跳 XML 语句;`java` 跳 mapper 方法声明,XML 语句放到 Go to Implementation(`Ctrl+Alt+点击`)上 |

## 排障:接口/方法没有箭头

按命中率排序,逐项排查(issue #7 六天排查的全部结论,已按此整理):

1. **插件是否激活** — 帮助 → 显示日志(或 IDE 日志文件),`grep "activate: mybatis-helper"`:0.7.44 起插件启动会写一条 info 日志;没有这一行,说明插件未激活(权限待确认、项目不受信、宿主过旧装不上),先解决激活,不要怀疑跳转逻辑。
2. **查找日志说了什么** — 日志文件默认记录 info 及以上,namespace 查找的三条日志(0.7.44 起为 info 级)是判读钥匙:
   - `namespace … -> N file(s)` — 查找成功,箭头应已出现;
   - `no mapper XML for … (proven miss…)` — 全项目搜索正常完成且确实没有该 namespace 的 XML:文件不存在,或**被忽略/排除**(见下一条);
   - `namespace search failed, will retry: …` — 搜索根本没跑成(索引未就绪、任务被取消),插件不缓存这次结果,下一次调用自动重试。
3. **XML 文件是否被 git 忽略或父仓库 ignore 盖住** — 宿主的文件发现(找文件、全文搜索)按设计跳过 git 忽略的文件。**根仓库的 `.gitignore` 会连坐嵌套的子 git 仓库**:`/zla**/` 这样的一条规则会让五个独立仓库里的全部源码对搜索"不存在"——表现为所有依赖文件发现的跳转插件全部失灵、项目文件统计明显偏少、打开过的文件例外(插件会登记打开过的 mapper XML,不再依赖搜索)。判别:`git check-ignore -v <xml 路径>`;解法:把子仓库作为项目/附加根打开(它自己的 ignore 规则不忽略它自己),或删掉父仓库的该条 ignore 后 `git add` 子目录(gitlink 化)。此布局的宿主侧改进已提上游(openidea#14456)。
4. **XML 是否在打开的项目根之外** — 查找在打开的项目范围内进行;XML 在根外时,把 XML 所在模块也打开(插件会跨打开的项目查找,但根外的目录扫不到)。
5. **IDE 刚启动就打开接口?** — 0.7.43 起失败查找不缓存、立即重试,箭头最迟在宿主索引就绪后的第一次编辑器调用出现;若长时间不恢复,回到第 1、2 步看日志。
6. **日志仍看不出原因** — 开 debug 复现:先完全退出 IDE,从终端 `RUST_LOG="info,ide_plugin=debug" <openidea 可执行文件> <项目路径>` 启动,复现"重启 → 打开 mapper 接口 → 打开 XML",再导出**覆盖完整过程**的日志。报 issue 时附上这一段。

## 更新日志(摘要)

- **0.7.44** — `<include refid>`/裸 `resultMap=`/`extends=`/`select=` 的 id 在同命名空间其它文件里时也能跳(issue #11,generator 拆分布局的 `Base_Column_List`);mapper XML 语句体里的 `#{…}`/`${…}` 可跳到 `@Param`/参数、点路径跳到参数类型的字段(issue #10),占位符行也有边栏箭头;插件启动写 info 日志(`activate: mybatis-helper`),namespace 查找的三条日志提为 info 级——"没有箭头"的排查不再依赖 debug 日志(新增排障节,含嵌套仓库被父仓库 ignore 的判别与解法)。
- **0.7.43** — IDE 启动后箭头更快恢复(issue #7):失败或被取消的 namespace 查找不入缓存、下次调用立即重试,查实的 miss 缓存缩短到 8 秒,XML 新建/变更立即清缓存;打开 mapper XML 会把自身登记进索引,miss 过的 Java 侧下一次调用即有箭头且随索引持久化;namespace 查找写 debug 日志。基于插件 API 1.26 构建,要求 OpenIDEA 0.1.63+(刷新调用不带 path,Java 侧标签页即时恢复)。
- **0.7.42** — Alt+Enter 生成 XML 语句:没有对应语句的 mapper 方法上,显示上下文操作提供 *Generate XML statement*,骨架按签名生成追加到 namespace 的 XML(或新建 mapper XML 并打开),一次可撤销的 workspace edit 补齐全部缺失方法(Java 接口,Kotlin 随后);新增 `definitionTarget` 设置,Ctrl+点击可在 XML 语句(默认)与 mapper 方法声明之间切换,另一种跳转走 Ctrl+Alt+点击(Go to Implementation);*MyBatis 助手* 右键子菜单只在 XML 文件里显示;包裹为 CDATA:右键选中的 SQL 片段,原位包上 `<![CDATA[…]]>`(一次可撤销编辑)。
- **0.7.4** — 转换为驼峰并复制:右键选中的列名/字段,小驼峰或大驼峰进剪贴板(菜单中文界面);后台索引不再耗尽宿主导航预算(运行时类型调用点不再发布死锚点,成员/声明扫描单遍化);重载方法不再互相跳转(行槽箭头走仅 XML 侧的 `xstmt:` key)。
- **0.7.2** — 类型化调用直达 XML:Service 里的 `userMapper.findById(id)` 直接跳到语句 id,不必绕道 Mapper.java;XML 内部跳转:类型(`resultType`/`type`/`ofType`/`javaType`)跳到类,`property=` 跳到字段或 getter,嵌套 `select=` 跳到语句,OGNL 首个标识符跳到参数属性;一个命名空间拆成多个 XML(mapper/ + extend/)时按整体解析。
- **0.7.1** — Kotlin mapper 接口:接口用 Kotlin 编写时,行号槽箭头与 Go to Definition 同样可用,编辑器内与后台索引均生效。
- **0.7.0** — 搜索框定位语句:输入 `命名空间.id` 直接跳到 mapper XML 里的语句位置,提供独立的 MyBatis Statements 标签页。
- **0.6.0** — 全项目后台索引:每个 mapper XML、mapper 接口和语句调用都从宿主索引获得行号槽箭头与 Go to Definition;编辑器提示索引进行中。
- **0.5.2 / 0.5.1** — 同一 mapper 的多次调用只解析一次 XML;命名空间→XML 索引随项目切换/正常退出持久化,下次启动恢复。
- **0.5.0** — 普通类中按名调用的语句获得跳转与行号槽箭头;调用方法与接收者类可配置。
- **0.4.0 / 0.3.0** — 结果映射(`@ResultMap` ↔ `<resultMap>`);注解 SQL 的 `#{…}`/`${…}` 跳转与补全。
- **0.2.0 / 0.1.0** — 命名空间、resultMap/extends、sql/include 跳转与 refid 补全;首个版本。

完整日志见插件设置页的 change notes。

## 许可

Copyright 2026 allon2。基于 [Apache-2.0](LICENSE) 许可发布;完整许可文本随安装包(`LICENSE`)分发,适用于每个发布的安装包。基于 OpenIDEA Plugin SDK(openidea-plugin,Apache-2.0,© OpenIDEA 贡献者)构建,编译进 `dist/plugin.wasm`;署名见 `NOTICE`。
