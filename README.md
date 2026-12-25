# EPICYCLE

EPICYCLE 用圆形表盘展示线路延迟、节点状态和流量。面板和管理后台使用英文。页面、上报 API 与 SQLite 存储由同一服务提供。面板、Linux 探针和独立 watchdog 分别由 Rust 程序 `linkscope-server`、`linkscope-agent` 和 `linkscope-watchdog` 提供。

线路、指标和历史可匿名查看，管理操作使用管理员会话，探针通过 HTTPS 和独立凭据上报。安装步骤见[公网部署与真实探针接入](deploy/README.md)。

在 **Notifications** 中配置 Telegram，点 **Save** 后可用 **Send test** 验证投递。**Maintenance** 设置维护静默，**Muted links** 可单独静默某条链路。后端持续检测异常并发送升级和恢复消息，浏览器关闭后也会运行。详见[通知说明](deploy/notifications.md)。

## 圆形总览

[桌面总览](docs/screenshots/overview.png) · [节点详情](docs/screenshots/node.png) · [手机总览](docs/screenshots/mobile-overview.png) · [手机节点](docs/screenshots/mobile-node.png)

大圆沿线路逐段画出测量结果。圆周上的点对应各条路径，鼠标悬停可切换路径，点击可固定。切换线路时指针先回收，抵达新位置后，标题和历史盘一起换到新线路。从节点详情返回时保留已固定的线路。调整窗口大小时，表盘和文字从原进度继续绘制。中心向外的每个关节代表一个节点。悬停关节查看读数，点击进入节点详情。点空白处可取消固定或返回总览。手机上可直接点按，或从右上角「⋯」菜单的 **Routes** 和 **Nodes** 选择线路和节点。

- 每段的圆半径反映该段延迟，同一条路径内共用比例尺，短段保留可点击的最小间距。细圈标出基线，异常时使用断续线。缺测段只留淡虚线，等待上报的节点为空心虚线圈，离线节点带有名称和呼吸圈。各段都有有效延迟时才绘制闭合轨迹并显示合计。
- 24 小时盘按分段分圈，每格 10 分钟。实线是 P50，半透明区域延伸到 P95。沿圆周移动可查看该时段的数值，并在大圆上对照相应分段。历史空白表示缺少有效读数。
- 线路比较盘共用毫秒刻度。悬停或点按查看基线和当前延迟的差值。最近一小时盘按分钟展示当前路径合计。
- 探测盘的外圈按路径排列分段，共用同一测量的路径同步出现回波。缺少读数时点为空心，向内的短线标出异常或缺测。内圈单独标记离线或等待首次上报的主机。悬停或点按可查看两端节点及异常原因。
- 到期盘以正上方为今天，顺时针一周为 365 天，短线标记月初。每个点代表一个到期节点，呼吸圈和下弧标出最早到期的一台。悬停或点按可看节点名和剩余天数。已过期的节点停在正上方，`T +` 表示逾期天数。在 **Nodes → Details → Expiry date** 选填到期日（`expiresOn`，YYYY-MM-DD），按 UTC+8 自然日计算。未填写或超过一年不画点。

### 入口和终点

没有主机探针的节点按相邻链路绘制。大圆的每条弧对应一个对端，共用同一延迟刻度，细线标出基线。点击圆周上的点可以切换节点。

- 两个历史盘分别显示近 24 小时的 P50–P95 延迟范围和丢包率（TCP 为超时率）。沿圆周移动或点按可查看每 5 分钟的读数。
- 点阵每点代表一个有采样的 5 分钟时段，最多 288 点。十二根辐条表示最近一小时，每根取同一时段各链路中最大的 P95 与 P50 之差，空心点表示缺少有效读数。
- 最小的盘优先显示到期信息。没有到期日时，显示经过此节点且各段均有延迟读数的路径数和路径总数。

### 主机

主机详情的大圆显示 CPU、内存、磁盘和流量配额，悬停或点按可查看核心数、容量和实际用量。中心图案由节点 ID 决定，在线时由三个相连的圆描出。点击圆周上的其他节点可直接切换，共用刻度留在原位。流量盘和延迟盘都按 UTC+8 展示最近 24 小时。今天的线较亮，昨天较暗，缺测时断开。

- 流量盘的左实线圆和右虚线圆分别表示下行和上行。两圆的面积按同一峰值缩放，下方是实时速率。外围曲线每 5 分钟取均值，下行向外、上行向内，各自按全天范围缩放。沿外圈移动或点按可看对应时刻的上下行速率。底弧显示计量到的收发总量。`month` 表示每月 1 日重置，`cycle` 表示另设重置日，`total` 表示不按月重置。没有分向计量时省略。
- 延迟盘每条相邻链路一圈。曲线按 5 分钟中位数相对全天常态的偏差起伏，整段探测失败用点标记。弧形文字由外到内列出对端和近 24 小时成功测量的平均延迟。放不下一行时先读上弧，再读下弧。悬停可查看基线、实时延迟和该链路近 24 小时的丢包率或 TCP 超时率。
- 进程盘按黄金角向外排点，每点代表一个进程，最多绘制 2000 点。下弧显示探针可见的进程总数和 IPv4、IPv6 使用中的 TCP、UDP 套接字总数（含监听）。对应上报字段为可选的 `host.procs`、`host.tcp`、`host.udp`，缺测显示为 —。
- 在线盘按 UTC+8 展示最近 30 天，顺时针从最早一天到今天。实点表示当天心跳可用率至少 99.9%，空心点表示无记录，向内的线越长表示缺报比例越高。呼吸圈标记今天，悬停或点按查看日期和可用率。探针节点的 `availability` 每天一项，按监控期间有心跳的分钟占比统计。首次上报前、停用期和还没结束的无心跳分钟不计入。升级时仅从留存的主机样本补录。
- 最小的盘显示剩余天数。悬停或点按可查看到期日。在 **Nodes → Details → Term · months** 填写付款周期（`billingMonths`，正整数月数）后，内弧显示本期已过的比例。从到期日往前推相应月数，遇到短月取月底。未填周期时只显示天数，未填到期日时显示 `T —`。付款周期与流量重置日各自独立。

总览大圆的四角沿圆弧写出黄金比例、边长递推、分段延迟之和与面积求和公式。进入节点详情后，左上显示系统与内核，右上显示架构与虚拟化类型，左下显示 CPU，右下保留中心曲线的公式。缺少主机信息时，相应位置显示地区、服务商或角色。探针启动时读取内核版本，并在可用时通过 `systemd-detect-virt` 识别虚拟化类型。上报的 `host.kernel` 和 `host.virt` 均为可选字段。

## 刷新与主屏幕

右上角的半圆可切换纸色和深色主题。「⋯」菜单中的 **Pause updates** 和 **Resume updates** 只控制当前页面。暂停更新或面板断连时保留上次快照、标出采样时间并停止轮播和实时回波。**Sign in** 用于登录，管理员和本地用户可通过 **Administration** 进入管理后台。

在 HTTPS 面板上选择 **Install app** 可添加到主屏幕。iPhone 在 Safari 的分享菜单中选择 **Add to Home Screen**。匿名访问时，离线重开可查看带时间的上次公开汇总，只包含探针数、异常链路数和总上下行速率。网络恢复后自动重新加载。

首页加载后会预缓存公开页面、绘图脚本、样式、字体和离线页。再次打开时优先从本机绘制，实时数据仍从面板读取。登录页、后台页面和接口响应不进入预缓存。要临时绕过首页缓存，可访问 `/?refresh=1`。

发布时一起更新 `dist/` 并重启面板服务，让新增资源进入静态索引。修改首页、离线页或其依赖时，同步更新 `sw.js` 的缓存版本和文件清单。

## 本地预览

在 Linux 上安装 Rust stable、Cargo 和[构建依赖](deploy/README.md#构建)，在项目根目录运行以下命令。预览启动器需要 Python 3，负责管理 Rust 子进程。

```sh
cargo build --locked --release --workspace
python3 run_local.py
```

打开 [总览](http://localhost:4186/) 或 [管理](http://localhost:4186/admin)。本机探针实际读取 Linux 的 CPU、内存、根文件系统和主网卡。独立运行的 `linkscope-agent --simulate` 每 5 秒上报示例主机和客户端接入，每 30 秒上报模拟分段测量。页面每 5 秒读取后端。主机超过 15 秒没有心跳会显示离线。延迟读数保留 45 秒，给下一轮测量预留上报时间。节点间分段和固定入口反测保留 7 天。主机、动态接入和线路合计保留 24 小时。升级后新增的历史从已有数据继续积累。

`python3 run_local.py --no-sim` 可单独运行后端和本机探针。预览拓扑只在首次启动时从 `examples/topology.json` 初始化。管理配置、用量、历史与每个探针的写入凭据保存在 `.local-state/`。以下命令可单独启动一个空配置的后端。

```sh
./target/release/linkscope-server --port 4188 --state ~/.local/share/linkscope
```

本地服务仅监听回环地址。已有配置会保留原来的名称。要查看最新英文示例，可用 `python3 run_local.py --state .local-state/preview-en --port 4187` 在独立目录启动预览。

## 管理拓扑

[桌面后台](docs/screenshots/admin.png) · [手机后台](docs/screenshots/mobile-admin.png)

打开 **Topology**，用 **Filter** 筛选列表，点「＋」新建。桌面端点搜索图标，再点搜索结果跳转。手机端点列表项后进入编辑页。

| 分类 | 操作 |
| --- | --- |
| **Nodes** | 选择节点类型，填写名称和测量地址。节点图案与详情表盘一致。**Connections** 展示相邻链路和实时读数。 |
| **Links** | 在 **Upstream** 和 **Downstream** 选择两端，在 **Checks** 设置测量方式和测量方。可查看经过该链路的线路和近 24 小时状态。 |
| **Routes** | 选择 **Entry**，在 **Path** 中逐段添加链路。仅含入口的线路显示为 **Direct**。更换入口会清空后续分段。 |

示例线路 **US West** 从 **Shanghai** 出发，经过 **Los Angeles** 到达 **San Jose**。点路径上的节点或链路可直接编辑。新建时点 **Create**，修改后点 **Save**。删除时按住 **Hold to delete** 约 1.2 秒，提前松手可取消。仍有引用时，后台会列出需先调整的链路或线路。

## 流量配额

在 **Nodes** 的 **Traffic** 区将 **Quota** 设为 **Monthly**，填写额度和 **Used this cycle**，单位为 GiB。**Counted traffic** 可选上行、下行、双向合计或本期上下行累计的较大值。重复上报不会重复扣量。**Shared** 节点还可选 **One way (owner)**，按所有者提供的数据填写用量。

**Reset day · UTC** 指定每月重置日。若当月没有该日期，取月末。跨周期的第一份报告按相邻计数器增量开启新周期。留空时可手动校准。节点详情的 **Traffic** 圈显示本期已用比例，**Unlimited** 显示 ∞，缺少额度或用量显示 —。

## 实际探针

主机探针每 5 秒发送心跳，并在同一响应中核对任务。首次连接或任务变化时下发完整清单，其余轮询只返回简短确认。直连上报复用控制连接，每段 TCP 探测独立建连。接近同时完成的测量最多等待 200 毫秒合并上报，慢任务单独送达。主机历史与汇总趋势每 5 秒入库，服务使用 SQLite WAL。

在 **Nodes** 中将 **Type** 设为 **Probe**。本地预览时将 **Source** 设为 **Live**。保存后可展开 **Setup** 查看节点 ID 和接入地址。后台保留旧版 Python 安装提示，按[部署说明](deploy/README.md#后台-setup-中的-python-提示)替换命令。对应的凭据文件位于服务状态目录的 `tokens/<节点 ID>`。将 `target/release/linkscope-agent` 和该节点自己的凭据放到 Linux 主机上。下面示例在服务所在的本机运行。远端探针可使用已连通后端的回环转发地址。

```sh
./target/release/linkscope-agent --id local --token-file .local-state/tokens/local --url http://127.0.0.1:4186
```

默认从系统路由读取主网卡，可用 `--nic eth0` 指定。本地预览和公网面板都可以只依靠服务器探针运行。

### 改链后同步测量

1. 在 **Nodes** 中为对端填写 **IP or hostname**。TCP 建连还需要 **TCP port**。
2. 在 **Links** 的 **Method** 中选择 **ICMP** 或 **TCP**，在 **Measure from** 选择探针端。**Schedule** 默认选 **In use**，只派发线路使用的分段。多条线路共用的分段只测一次，最后一条引用移除后撤销任务。需持续独立监控时选 **Always**。ICMP 需要探针所在系统提供 `ping`。
3. 在 **Routes** 中按顺序连接各段，面板汇总分段延迟。探针可以测量到 **Shared** 节点代理地址的 TCP 建连耗时。
4. 探针每 5 秒领取任务并发送主机心跳。新增或改链后，受到影响的探针自动领取新版任务，每 30 秒测量一轮。每个探针最多同时测 4 项，每项完成便上报。

改链后，当前表盘使用新的测量版本。收到首个匹配的结果前对应分段留空。可通过历史接口按版本查询。旧任务已经在途的结果按原版本归档。升级前已有的测量归入 v0。旧的 `--checks` 文件仍可给迁移时的初始任务补充未填写的目标。改链后，以后台派发的目标为准。本地文件显式填写任务的整数 `version` 时，其设置也只对该版本有效。

设置 `LINKSCOPE_FIXED_INGRESS=zhejiang` 后，**Zhejiang Telecom** 和 **Zhejiang Unicom** 分别对应一条可选路径。每个担任线路首跳的主机探针每 30 秒向两个测点各发送三次 ICMP Echo。同一首跳被多条线路共用时只测一组。

线路合计为所选入口的反测 RTT 与后续各段 TCP 建连或 ICMP 延迟之和。未启用固定入口时，已授权的 `access.<名称>` 适配器可提交接入记录。存在动态接入时，按来源分别计算路径，缺少接入记录时只显示配置的节点间分段。直连线路只有接入段。

## 上报接口

`POST /api/v1/reports` 接受 JSON，请求头为 `Authorization: Bearer <该探针凭据>`。每个请求使用 Unix 毫秒时间戳。同一探针重复提交相同的时间戳和内容可安全重试。每个批次原子写入。服务根据拓扑配置校验可上报的主机、分段和线路。示例主机上报如下，发送时将 `at` 替换为当前时间。

```json
{"reporter":"local","at":1795489200000,"source":"system","host":{"cpu":12.5,"up":1.8,"down":3.4,"nic":"eth0","boot":1795400000000,"txBytes":1200000,"rxBytes":3400000}}
```

同一凭据可读取 `GET /api/v1/tasks?reporter=<自身 ID>&source=system`。`links` 和 `routes` 分别为分段任务和旧版客户端测试任务。默认只派发分段任务，`routes` 为空，移出的任务即撤销。每项含 `version`、`observer`、`target`、测量方法和目标。固定入口模式下，首跳主机还会在 `references` 中收到两个 ICMP 地区目标。任务清单附带 `planTag`，下次领取或在心跳中使用 `?tasks=1` 时可附加 `known=<planTag>`。收到 `{"unchanged":true}` 时，探针继续执行已有清单。分段结果回传原任务的版本、测量方和目标。例如一段 TCP 上报可写成以下形式。

```json
{"reporter":"hk-relay","at":1795489200000,"source":"system","links":{"hk-jp":{"version":3,"observer":"hk-relay","target":"jp","latency":42.3,"failureRate":0,"tcpTimeout":0}}}
```

百分比字段使用 0–100，速率使用 Mbps，延迟使用毫秒。ICMP 使用 `packetLoss`，TCP 使用 `failureRate` 标记建连失败。单次超时另记 `tcpTimeout: 100`，握手成功或收到拒绝记 0。TCP 建连超时率取最近一分钟有明确响应或超时结论的样本。旧版客户端整线任务只在面板显式设置 `LINKSCOPE_ROUTE_TESTS=1` 时允许派发和上报。公网面板使用默认关闭设置，线路图和历史统一展示分段合计。接入快照 `sessions` 附带 `routeVersions`，内容是客户端任务响应中所有 `profiles` 的 ID 与版本映射。空会话列表表示这一来源的接入已结束。

`GET /api/v1/state` 返回当前拓扑。可附带 `?trend=all` 或 `?trend=<线路 ID>`，仅取对应的趋势。省略参数时返回全部趋势。`GET /api/v1/versions?kind=route&id=<线路 ID>` 列出当前和保留的旧版本，链路使用 `kind=link`。历史接口 `GET /api/v1/history?kind=route&id=<线路 ID>&minutes=60&version=3` 读取指定版本，省略版本时读取当前记录。附带 `resolution=bars` 时按时段汇总数据，可用于 `link`、`peer`、`reference` 和线路的 `summary`。`points` 每项含时段中点 `t`、轮次 `n`、中位数 `p50`、最高值 `max`、平均丢包或超时 `loss`、失败轮次 `fails`、抬升轮次 `high` 和状态 `status`。响应另附窗口统计 `stats` 和基线 `baseline`。线路可用 `carrier=<地区测点 ID>` 读取所选运营商的估算。`kind=host&minutes=1440&resolution=averages` 一次返回五个主机指标的 48 个半小时均值。1 小时和 24 小时的分段统计及主机均值按分钟共享，结束时间向上取整到下一个整分钟，同一分钟内的请求只计算一次。后台每分钟为最近 10 分钟查看过的序列预热，最多同时跟踪 128 条。预热期间可先读上一分钟的结果，其余序列按需计算并共享。配置修订后重新计算。查询历史版本时可携带归档标识（例如 `archive=route/main/3`），该版本的合计和分段都按归档的精确截止时间共享结果。5 分钟逐轮视图保留原始时间。

圆形面板使用 `GET /api/v1/history?resolution=dial&kind=link&id=hk-jp&minutes=1440` 一类请求。延迟点增加 `p95` 和有效丢包或超时样本数 `lossSamples`，缺测时保留时间位置。主机数据使用 `v.down`、`v.up`，单位为 Mbps。

| 时段（分钟） | 数据类型 | 采样间隔 |
| --- | --- | --- |
| 60 | `summary`、`link`、`reference`、`peer`、`route` | 1 分钟 |
| 1440 | `link`、`reference`、`peer` | 10 分钟 |
| 10080 | `link`、`reference` | 10 分钟 |
| 1440 | `host` | 1 小时 |

节点详情在上述 1440 分钟的 `dial` 查询中加 `step=300`，取回 288 个 5 分钟点。请求步长单位为秒，响应的 `step` 单位为毫秒。延迟响应的 `stats.avg` 按全天所有成功测量计算。状态接口中的 `billingDownBytes` 和 `billingUpBytes` 是探针节点本期记录的收发字节增量，未计量时为空。

查询 `summary` 时可指定 `carrier`（固定入口的 `referenceId`）或 `peer`（当前接入链路 ID），两者互斥。沿用状态接口返回的标识和测量版本。表盘数据按分钟刷新。

## 测试

测试使用临时 SQLite、回环地址和模拟通知。新旧对照保留了 `backend/` 和 `probes/` 下的 Python 实现，部署无需复制它们。对照测试需要 Python 3.11+、OpenSSL 命令和可由普通用户运行的 `ping`。

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo build --locked --workspace
cargo test --locked --workspace
python3 -m unittest discover -s tests
python3 agent/tests/test_interop.py
python3 tests/rust_server.py
python3 tests/rust_dashboard.py
python3 tests/rust_agent_http.py
```

`rust_server.py` 将原有公网面板用例重放到 Rust HTTP 服务，并验证任务版本、去重和计费。`rust_dashboard.py` 逐字段对照动态接入、浙江双入口和历史盘。`test_interop.py` 对照新旧探针，`rust_agent_http.py` 用两个 Rust 程序验证运行中改链和预览。

面板跨分钟预热、SQLite 临时写入和 HTTPS 探针内存的隔离对照见[本地性能验证](docs/performance.md)。
