MyBatis Helper — mapper 导航与补全插件(OpenIDEA)。

- **Mapper ↔ XML 双向跳转** — mapper 接口(`com.acme.UserMapper`)与 `<mapper namespace="com.acme.UserMapper">` 的 XML 互相指向:命名空间、方法、语句 id 上都有行号槽箭头和 Go to Definition。
- **Alt+Enter 生成 XML 语句** — mapper 方法没有对应 XML 语句时,*显示上下文操作* 提供 *Generate XML statement*:骨架追加到 namespace 解析到的 XML(或新建 `src/main/resources/mapper/<接口名>.xml` 并打开),`resultType`/`parameterType` 与 `#{…}` 占位符按方法签名生成。一次操作补齐全部缺失方法,整个过程一次撤销。
- **类型化调用直达 XML** — Service 里写 `userMapper.findById(id)` 时,方法名直接跳到 XML 语句的 `id`(行号槽箭头 + Go to Definition),与 MybatisX 相同、不必绕道 `Mapper.java`。接收者的声明类型写在同一文件里(字段、参数或局部变量),Java 与 Kotlin 都支持。更想要 IDE 原生行为?*Ctrl+Click target* 设置可把跳转切回 mapper 方法,XML 语句放到 Go to Implementation(`Ctrl+Alt+点击`)上。
- **XML 内部跳转** — `resultType`/`parameterType`/`type`/`javaType`/`ofType` 跳到 Java 类,`property="…"` 跳到外层标签所指类的字段或 getter,`<association select>`/`<collection select>` 跳到另一条语句,OGNL 表达式的首个标识符(`<if test="user.age > 18">`、`<foreach collection="ids">`)跳到参数的属性,语句体里的 `#{…}`/`${…}` 跳到 `@Param`/方法参数,点路径 `#{user.name}` 跳到参数类型的字段。裸类型名(`resultType="User"`)匹配所有同名的类,与 MyBatis 别名行为一致。JDK/运行时类(`java.util.HashMap`)在项目里没有源码,不产生链接。
- **结果映射** — `@ResultMap` 跳到 `@Results(id)` 或 XML `<resultMap>`;XML 里的 `resultMap=` / `extends` 也能跳。
- **sql 片段** — `<include refid="…">` 跳到 `<sql id>`——本文件或同命名空间其它文件(generator 拆分布局)里的都行,并支持 refid 补全。
- **注解 SQL** — `@Select` / `@Insert` / `@Update` / `@Delete` 里的 `#{…}` / `${…}` 跳到 `@Param` / 方法参数并支持补全;纯注解 mapper 不需要 XML。
- **按名调用语句** — 普通类里按名调用语句(如 `getSqlSession().selectList("com.acme.UserMapper.findById", params)`),字符串字面量跳到 XML 语句的 `id` 并显示行号槽箭头。调用的方法名和接收者类可在设置中配置。
- **搜索框定位语句** — 在搜索框输入 `命名空间.id`(如 `com.acme.UserMapper.findById`),直接跳到该语句在 mapper XML 中的位置。插件提供独立的 **MyBatis Statements** 标签页;只输 id(`findById`)时按前缀匹配项目里的各个命名空间,命名空间后加一个点则列出它的全部语句。
- **转换为驼峰并复制** — 选中一个列名或字段(双击即可选中)后右键,*MyBatis 助手* 子菜单把选中文本转成小驼峰(`PARENT_DEPID` → `parentDepid`)或大驼峰并复制到剪贴板。按下划线、点号、空格和驼峰大写切词,混入的引号等杂散分隔符会被丢弃;菜单提供中文界面。
- **包裹为 CDATA** — 选中一段 SQL(常含 `<`、`<=`、`&&` 等 XML 会当作标记的字符)后右键,*MyBatis 助手 → 包裹为 CDATA*:选区原位包上 `<![CDATA[…]]>`,一次可撤销的编辑。对已包裹的文本再跑一次不会嵌套定界符;含 `]]>` 的选区会被拒绝并提示;只有光标没有选区时会提示先选中文字。*MyBatis 助手* 右键子菜单只在 XML 文件里显示。
- **后台全量索引** — 项目里的每个 mapper XML、mapper 接口和语句调用字符串都由宿主的 document indexers 在后台建立索引,跳转直接从内存图返回,不再等待交互式调用;编辑器会显示索引进度。失败的查找(宿主索引未就绪)不入缓存、下次调用立即重试,打开过的 mapper XML 会把自身登记进索引供 Java 侧直接命中。每次 namespace 查找都向 IDE 日志写一条 info 级日志(`namespace … -> N file(s)` / `no mapper XML for … (proven miss…)`),"没有箭头"的报告拉日志 grep 即可定位;README 的排障节按命中率列出已知原因——包括父仓库 `.gitignore` 把嵌套子仓库整个挡在文件发现之外的情形。
- **跨模块查找** — 工作区里 mapper XML 与调用方不在同一模块根目录时,插件会在其他打开的项目中继续查找(优先按文件名,再按 `namespace` 搜索),后台扫描可随时取消。
- **一个命名空间多个 XML** — 命名空间拆成 `mapper/Foo.xml` 加手写的 `mapper/extend/Foo.xml`(generator 的常见落地方式)时按整体解析:接口方法在两个文件里都有箭头,语句调用与搜索框定位也覆盖全部文件。
- **索引持久化** — 命名空间→XML 的索引在切换项目或 IDE 正常退出时写入插件存储,下次启动直接恢复;每次使用前会重新读取 XML 校验,文件移动或删除会自动失效。

需要插件 API 1.26 或更高版本的 OpenIDEA。
