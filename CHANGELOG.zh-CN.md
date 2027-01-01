# 更新日志

## 0.7.44

- **`<include refid>` 能找到同命名空间其它文件里的片段(issue #11)** — 命名空间拆成 `mapper/Foo.xml` 加手写 `mapper/extend/Foo.xml`(generator 的落地方式)时,generator 生成的 `Base_Column_List` `<sql>` 在基础文件里,扩展文件里的 `<include refid="Base_Column_List"/>` 之前跳不过去:裸 refid 只在发起 include 的文件里找。现在裸 `refid`/`resultMap`/`extends`/`select` 的 id 在当前文件找不到时,会继续在同命名空间的其它文件里找(查找照常缓存),跳到片段所在处。同样的兜底适用于 id 在命名空间其它文件里的裸 `resultMap=` 和嵌套 `select=`。
- **mapper XML 里的 `#{…}` 可以跳到参数和字段(issue #10)** — 语句体里的占位符现在可导航:`#{id}` 跳到 mapper 方法的 `@Param("id")`/参数,点路径 `#{user.name}` 跳到 `User` 类(参数 `user` 的类型)的 `name` 字段,`parameterType` 语句上的裸值(`count(User query)` → `#{name}`)跳到 PO 的字段。每个占位符所在行也会出现边栏箭头,与语句 id、`property=` 引用一致。三段及以上的点路径不解析(中间段的类型需要成员类型回溯),宁可没有也不跳错字段;解析不了的值保持原样。
- **IDE 启动后箭头更快恢复(issue #7)** — IDE 刚启动时宿主的文件索引还在构建,此时打开的 mapper 接口可能随后 30 秒都没有箭头:namespace 查找失败一次("索引未就绪"),失败被当作"确实没有"缓存,窗口期内每次重试都被缓存挡回。现在失败或被取消的 namespace 搜索是*不确定* miss,完全不入缓存——下一次编辑器调用立即重试,宿主能回答的那一刻箭头就出现。真正查实的 miss(搜索正常返回且各处都没有该 namespace)仍缓存,但从 30 秒缩短到 8 秒;mapper XML 新建或变更(git pull、generator)会立即清掉本项目的缓存 miss,不等 TTL 过期。
- **打开 mapper XML 立刻修好 Java 侧** — 刚打开或解析过的 mapper XML(读出 `namespace`)会把自身登记进 namespace 索引,之前 miss 过该 namespace 的 Java mapper 在下一次编辑器调用就拿到箭头,无需任何查找。登记并入已有条目(拆成 `mapper/` + `mapper/extend/` 的命名空间保留全部文件),且与所有索引条目一样持久化,下次会话开局即有。这正是 issue #7 报告者自己找到的"先打开 XML"工作法,现在变成自动且持久的行为。
- **查找可诊断** — namespace 查找写入 IDE 日志,**info 级**(0.7.44 起):`namespace … -> N file(s)`、`no mapper XML for … (proven miss…)`、`namespace search failed, will retry: …`,再遇"没有箭头"的报告,拉日志 grep 即可定位,不用猜——最初发的是 debug 级,根本进不了日志文件,issue #7 前两轮各浪费一天就浪费在这里。插件启动时也会写一条 info 日志(`activate: mybatis-helper starting …`),"插件到底激活没有"——这类报告的第一个问题——从此看日志就能回答(权限待确认、项目不受信、宿主过旧装不上,都表现为没有这一行)。README 新增双语*排障:接口/方法没有箭头*一节,按命中率排出全部原因,包括最新发现的那个:根仓库 `.gitignore` 盖住嵌套子 git 仓库(`/zla**/`),宿主文件发现层把子仓库全部源码当"不存在",依赖文件发现的跳转插件一损俱损(用户侧解法:子仓库开为项目或 gitlink 化;宿主侧改进在上游 openidea#14456)。
- **基于插件 API 1.26 构建** — 插件改用 1.26 SDK 构建(engines `^1.26`),要求 OpenIDEA 0.1.63 及以上;打开或新建 mapper XML 后的即时重问走 `project.refresh_line_markers`(API 1.24)且不带 path,让项目里所有 Java/Kotlin 编辑器都重问 provider(带 path 的刷新只会到达显示那个 XML 文件的编辑器,永远到不了拿着旧空答案的 mapper 接口标签页)。老版本宿主直接装不上,而不是装上后静默缺功能。

## 0.7.42

- **Alt+Enter 生成 XML 语句** — mapper 接口的方法没有对应 XML 语句时,把光标放在方法上按 **Alt+Enter**(显示上下文操作),现在会提供 *Generate XML statement*:语句骨架写入接口 namespace 解析到的 mapper XML(`</mapper>` 之前,按文件自身缩进);namespace 连文件都没有时,新建标准布局的 `src/main/resources/mapper/<接口名>.xml`(DOCTYPE + namespace + 全部缺失方法的语句)并打开。一次生成补齐接口所有缺失的方法,整个过程是一个可撤销的 workspace edit。骨架按方法签名生成:返回非 void 且名字不带写入动词的方法生成 `<select … resultType="…">`;`insert`/`update`/`delete` 按动词落标签(`int insert(…)` 仍是 `<insert>`——返回受影响行数是常态);单参数的 insert 带 `parameterType`;参数逐个变成 `#{…}` 占位符(点分类型取末段简单名,即 MyBatis 别名);无返回值且名字无动词的方法给 `update` 形骨架。本版先支持 Java 接口,Kotlin 随后。
- **Ctrl+点击目标可配置** — 新增设置 *Ctrl+Click target (Go to Definition)*(`definitionTarget`),选择在 mapper 方法或类型化调用(`userMapper.findById(id)`)上 Ctrl+点击去哪里:`xml`(默认,与之前一致)直接跳 XML 语句;`java` 则让 Ctrl+点击保持 IDE 原生的声明跳转,XML 语句挪到 **Go to Implementation**(`Ctrl+Alt+点击` / `Ctrl+Alt+B`)——XML 一侧的语句 id 用 Ctrl+Alt+点击也能跳回 mapper 方法。两种模式下行号槽箭头都指向 XML 语句,字符串调用(`getSqlSession().selectList("…")`)的跳转也始终跟随 XML。
- **MyBatis 助手 右键子菜单只在 XML 文件里显示** — 编辑器右键菜单的三个条目(转换为驼峰并复制、转换为大驼峰并复制、包裹为 CDATA)此前出现在所有编辑器里,在 Java/Kotlin/SQL 等几乎用不上 CDATA 包裹或 mapper 驼峰转换的文件里只是噪音(用户反馈)。菜单条目现在带上 `when = "editorLangId == xml"`,宿主在其他语言的编辑器里隐藏整个子菜单。`editorLangId` 在菜单渲染时求值,读的是编辑器的语言——不像 `editorFocus`:打开的菜单自身持有焦点,菜单显示期间它恒为 false(此前条目因此不带 `when`)。命令本身仍可从 Find Action 或快捷键在任何文件里运行。
- **CDATA 包裹** — 在任意编辑器里选中一段 SQL 后右键,选 *MyBatis 助手 → 包裹为 CDATA*:选区会在原位包上 `<![CDATA[…]]>`,一次可撤销的编辑。mapper XML 里的 SQL 常含 `<`、`<=`、`&&`,XML 会把它们当标记解析;现在一次右键即可转义。对已包裹的文本再跑一次不会嵌套定界符;含 `]]>` 的选区(XML 的 CDATA 段无法容纳该序列)会被拒绝并提示;只有光标没有选区时会提示先选中文字;多个选区只包裹右键所在的那一个。插件由此新增 `editor.write` 能力(该命令会编辑文档;驼峰转换命令仍然只读取和复制)。

## 0.7.41

- **文本块不再触发崩溃** — 含全角标点(`。`、`「`、`：`…)的 Java 文本块(`"""…"""`)此前会让后台索引以 *"exceeded its CPU budget (5000000000 fuel per call)"* 崩溃,重启后在同一个文件上再次崩溃(issue #6,@AngleSay 提供了完整的根因分析)。两个原因叠加:扫描器把 `"""` 读成两个空字符串加一个普通引号(文本块正文因此作为代码暴露给它们),而 `class_members_of` 的标识符分支按第一个**字节**判断——`。` 的首字节 0xE3 转成 char 是 `ã`,是标识符字符——但随后按整字符的 run 扫描在 `。` 上找不到任何标识符字符,游标原地不动,直到燃料耗尽。现在文本块在所有 Java 扫描器里都按一个字面量跳过,成员分支只在完整的标识符字符上进入,游标必然前进。非 ASCII 字段名(`int 计数;`)照常解析,文本块里的注解 SQL(`@Select("""…#{id}…""")`)照常补全和跳转 `#{…}` 参数,字符串为文本块的语句调用(`selectList("""ns.id""")`)照常导航(块内缩进会被裁掉)。

## 0.7.4

- **转换为驼峰并复制** — 在编辑器里选中一个列名或字段(双击即可选中)后右键,右键菜单的 *MyBatis 助手* 子菜单里有两项:**转换为小驼峰并复制**(小驼峰)和**转换为大驼峰并复制**(帕斯卡/Pascal)。`PARENT_DEPID`、`parent_depid` 或 `ParentDeptId` 会转成 `parentDepid` / `ParentDepid` 并复制到剪贴板,可直接粘贴进 resultMap、实体类或 Service。选中文本按下划线、点号、空格和驼峰大写切词(`parseXMLString` → `parseXmlString`),混入的引号等杂散分隔符会被丢弃,复制结果通过通知提示。所有编辑器都可用(mapper XML 里的 SQL、Java、Kotlin…);只有光标没有选区时会提示先选中一个字段。
- **后台索引不再耗尽宿主的导航预算** — Service 里运行时类型的调用点(`Map`/`List`/`String` 局部变量或字段上的 `map.get(k)`、`list.add(x)`、`s.isEmpty()`)此前每处都会发布一条 `tstmt:` 锚点,而其 key 指向的方法不可能被任何 mapper 接口定义。这些死锚点是真锚点的五倍(某项目 72,663 条锚点里 39,012 条是死的),把宿主项目级关联图推过预算上限,索引扫描的后续文档全部被跳过(*"navigation association limit reached"*),每次会话有数百个文件丢失全部导航。后台索引现在只对真正可能是项目 mapper 接口的类型发布类型化调用锚点:带点的 JDK 类型和常见运行时类型不再发布。真实的(mapper 类型的)调用点不受影响。同时消除了同一文件的多轮重复扫描:此前每个类的成员都要从头再扫一遍文件找声明(生成的含内部类的 Example 类每个内部类都重扫一次全文),每个类型化调用点还要横扫文件的全部声明来找接收者——现在两者都从每文件一遍扫描得出。加上死锚点洪泛,这两处正是超大项目(6,000+ Java 文件)上残余的 *"exceeded its CPU budget"* 崩溃来源。
- **重载方法不再互相跳转** — 在一个并非 mapper 的普通接口(没有 `@Mapper`、也没有对应 XML)里,两个同名重载的行槽箭头会互指:点这一个跳到另一个,再点跳回来。根因是后台索引的语句 key(`stmt:{命名空间}.{id}`)只按方法名区分——重载共享同一个 key,而宿主把行槽箭头解析到同 key 的其他定义上。方法行槽箭头现在改走一个新的仅 XML 侧定义的 key(`xstmt:`),跳转目标只可能是 XML 语句:不是 mapper 的接口不再出现任何箭头;mapper 的重载方法各自指向服务其共享 id 的 XML 语句(id 缺失时无箭头);同一 XML 文件里的重复 id 也不再让箭头多出目标。从调用字符串 Go to Definition 的行为不变,仍会列出全部定义。

## 0.7.3

- **大文件不再触发崩溃** — 此前后台索引遇到一个较大的 Service 类就会以 *"exceeded its CPU budget (5000000000 fuel per call)"* 崩溃,重启后在同一个文件上再次崩溃。根因是平方复杂度:5 个扫描器把每个匹配的偏移转为行号/列号时都从头重扫整个文件(SDK 的 `position()` 单次 O(n)),声明扫描器还在每个 `}` 处回扫全部已收集声明来补块结束行。现在每次扫描只正向走一遍文件(用插件自带的增量转换器),每个 `}` 只回填自己块作用域内的声明——整体单遍线性;范围与之前逐字节一致(新增测试在 400 方法的类上与 SDK 的答案逐一比对)。

## 0.7.2

- **类型化调用跳转** — 普通类(Service)里的 `userMapper.findById(id)` 直接跳到 mapper XML 的 `<select id="findById">`:调用行有行号槽箭头,方法名支持 Go to Definition,不必绕道 `Mapper.java`。接收者的声明类型写在同一文件里(`private UserMapper userMapper;` —— 字段、构造器/`@Autowired` 参数或局部变量)即可;Java 与 Kotlin 的 Service 都支持。与 MybatisX 相同的体验,但不用离开 Service。
- **扫描更健壮** — Java/Kotlin 扫描器(类型声明、类成员、类型化调用点及其声明)按完整 UTF-8 字符推进,合法的非 ASCII 标识符(`int 计数;`、`val mapper: 用户映射`)不再中断后台索引;接收者的声明按词法作用域解析——两个方法有同名 mapper 参数(`users(UserMapper mapper)` / `audits(AuditMapper mapper)`)时各自跳到自己的 mapper XML,而不是都跳到第一个。
- **类型跳转** — 语句上的 `resultType`/`parameterType`、resultMap 上的 `type`、嵌套映射上的 `javaType`/`ofType` 可跳到 Java 类的声明,编辑器内与后台索引均生效。全限定名解析到确切的类;裸名(如 `resultType="User"`)匹配所有同名的类,与 MyBatis 别名的行为一致。JDK/运行时类(`java.util.HashMap`、`kotlin.*` 等)在项目里没有源码可跳,不产生链接——也不会占用后续项目类的查找配额。
- **属性跳转** — `<id>`/`<result>`/`<association>`/`<collection>` 上的 `property="…"` 跳到外层 `type=`/`ofType=`/`parameterType` 所指类的字段或 getter;getter 归并到它返回的字段。
- **嵌套语句调用** — `<association select="…">` / `<collection select="…">` 跳到所指语句:裸 id 在本命名空间内解析,带点的 id 解析到其他 mapper。
- **OGNL 跳转** — `<if test>` / `<when test>` / `<bind value>` / `<foreach collection>` 里表达式的首个标识符跳到参数类型的属性(`user.age > 18` 链接 `user`);字符串字面量与 `@Class@method` 静态引用不链接。
- **一个命名空间对应多个 XML** — 命名空间拆成 `mapper/Foo.xml` 加手写的 `mapper/extend/Foo.xml`(generator 的常见落地方式)时按整体解析:接口方法在**两个**文件里都有箭头,各自指向真正定义该 id 的文件;语句调用、`resultMap=`/`select=` 引用与搜索框定位同样覆盖命名空间的全部文件。此前只保留找到的第一个文件,extend 文件里的语句没有箭头。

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
