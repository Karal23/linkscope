# Rust 运行时本地性能验证

以下是 Linux x86_64 上相对 `ce30865029fa` 的隔离样本。计数取自被测进程的 `/proc`。用同一台机器、同一工具链和相同负载比较，不能从这些值推算线上某次尖峰的成因或实际落盘量。

## 面板与 SQLite

从仓库根目录执行。临时目录需要能运行二进制，文件系统会影响临时写入计数。完整五组并行测试会复制十份临时数据库。

```sh
base=$(mktemp -d)
git archive ce30865029fa | tar -x -C "$base"
(cd "$base" && cargo build --locked --release --workspace)
cargo build --locked --release --workspace
cp "$base/target/release/linkscope-server" "$base/server-base"
python3 tests/perf_runtime.py --plans
python3 tests/perf_runtime.py "$base/server-base" target/release/linkscope-server \
  --seconds 110 --modes reports state browse warm hot
```

脚本在回环上运行真实 HTTP 服务。每个进程从同一份已完成 WAL 检查点的合成库开始，共 409,680 行，包含约一天的主机及汇总、七天的链路。5 个模拟探针每 5 秒心跳并领取任务，每 30 秒上报 6 段 TCP 和 4 个浙江 ICMP 入口，组成 6 条线路。除 `reports` 外，每 5 秒读取一次状态。历史请求并发为 4。

本次 110 秒跨过两个整分钟。表中数值顺序为基线 → 优化版。CPU 时间含首次加载，5 秒峰值按单核折算，每秒采样并剔除最初 5 秒。计时粒度 10 ms，相当于 5 秒窗口内 0.2 个百分点。复跑时跨分钟次数、并发竞争和缓存状态会有差异。

| 场景 | CPU 秒 | 5 秒峰值 | write_bytes 增量 MiB | cancelled_write_bytes 增量 MiB | PSS 采样峰值 MiB |
|---|---:|---:|---:|---:|---:|
| reports 仅上报 | 0.21 → 0.22 | 0.4% → 0.6% | 9.58 → 9.58 | 0 → 0 | 10.14 → 10.01 |
| state 上报加状态，无历史 | 0.26 → 0.24 | 0.4% → 0.6% | 9.57 → 9.57 | 0 → 0 | 12.18 → 11.92 |
| browse 每分钟查看一条路径的 4 个表盘 | 0.42 → 0.32 | 0.6% → 0.4% | 9.57 → 9.57 | 0 → 0 | 22.45 → 18.45 |
| warm 首次请求 37 个表盘，随后只自动预热 | 2.11 → 0.95 | 5.8% → 0.8% | 112.32 → 9.75 | 102.75 → 0 | 41.25 → 28.32 |
| hot 每分钟重读全部 37 个表盘 | 2.19 → 1.09 | 6.6% → 1.0% | 112.32 → 7.60 | 102.75 → 0 | 42.38 → 28.23 |

- 37 个表盘包括 5 个主机、10 段链路各两种分辨率、6 条线路各两个入口。`warm` 首个 5 秒的 CPU 时间为 1.31 → 0.68 秒，其后 105 秒为 0.80 → 0.27 秒。首次加载仍需读完整窗口。
- 重读时单次请求 P95 在 `browse` 为 11.75 → 6.54 ms，在 `hot` 为 5.65 → 8.04 ms。后者共 111 次请求，返回上一分钟的次数从 22 降至 0。整分钟附近仍允许先返回上一分钟并排队刷新，命中次数取决于请求到达时刻。
- `warm` 的 `rchar` 从 1,143 降至 337 MiB，含页缓存命中。主库文件增长 0.033 → 0.035 MiB，WAL 文件采样峰值 2.04 → 1.98 MiB。两项进程写入计数均不能当作设备写入，WAL 文件也会复用。

### 定位与精度

`--plans` 用 Python 所链接的 SQLite 单独检查 24 小时主机的 288 个桶，并断言两组结果相同。系统 SQLite 3.45.1 和项目随附的 3.50.2 都测到旧查询命中索引后又执行 `USE TEMP B-TREE FOR GROUP BY`。主机 JSON 随分组键进入排序，单次写入及取消写入各 7,188,480 字节，主库和 WAL 长度均未变化。改用 `(kind,id,at)` 分桶范围扫描后两项均为零。普通降采样仍可出现临时 B 树，先用覆盖索引选时间戳，再查每桶最后一条正文。SQLite 耐久性、检查点和临时存储设置保持原状。

实时日盘按配置修订、类型和实际序列标识共享时间戳及两个原始数值，常驻行缓冲合计上限 131,072 行，在本机约 5 MiB。每次重读上一窗口末尾 7 分钟及新增部分，覆盖 5 分钟补报、向上取整和在途提交。不同时间桶分别计算均值、分位数和丢包状态。修订变化、暂停查看旧时间及归档不会沿用错误窗口。热点仍保留 10 分钟、最多 128 项，跨分钟优先刷新已返回旧值的请求。历史 HTTP 同时处理两项，以限制冷加载争用。

## HTTPS 探针

依赖 Python 3、OpenSSL 命令和普通用户可执行的 `ping`。脚本只连接回环临时服务，生成临时根证书、中间证书和服务证书。每 5 秒采样一次，任务包括两段 TCP 和两个 ICMP 入口。以下命令延用前面的 `base`，在 Debian/Ubuntu x86_64 上让每次运行仅由模拟面板和探针共享同一份 OpenSSL。其他系统按 `ldd` 调整库路径。

```sh
cargo build --locked --profile probe -p linkscope-agent --features curl/static-curl
libs=$(mktemp -d)
cp -L /lib/x86_64-linux-gnu/libssl.so.3 /lib/x86_64-linux-gnu/libcrypto.so.3 "$libs/"
for agent in "$base/target/release/linkscope-agent" target/release/linkscope-agent target/probe/linkscope-agent
do
    LD_LIBRARY_PATH="$libs" python3 agent/tests/perf_https.py "$agent" --seconds 135
    python3 agent/tests/perf_https.py "$agent" --seconds 135 --private-libs
done
```

PSS 取第 30 至 135 秒采样中位数。私有内存为共享库对照组最后一次采样的 `Private_Clean + Private_Dirty`。各进程各完成 27 次心跳、5 轮任务，复用一条 HTTPS 连接。

| 构建 | OpenSSL 由两端共享时 PSS | OpenSSL 独占时 PSS | 私有内存 | 堆 PSS |
|---|---:|---:|---:|---:|
| 基线 release | 6.13 MiB | 8.23 MiB | 3,936 KiB | 1,260 KiB |
| 优化版 release | 5.30 MiB | 7.46 MiB | 3,084 KiB | 608 KiB |
| 优化版 probe | 4.95 MiB | 7.04 MiB | 2,712 KiB | 600 KiB |

上表中，优化版 release 的共享组使用工作区构建，独占组单独构建 `-p linkscope-agent`，两者可执行文件大小相差约 19 KiB。另用单独构建的 release 连续运行 600 秒，120 次心跳、20 轮探测共用一条连接。末次 PSS 为 4.66 MiB，前期曾超过 5 MiB。堆约 608 KiB，后期 OpenSSL 驻留页减少。

本机使用随包编译的 libcurl 和动态 OpenSSL 3。Linux 下这组依赖支持先从证书哈希目录按需读取，验证失败且尚未发出 HTTP 请求时恢复原 CA 包重试一次。显式 `SSL_CERT_FILE`、系统 libcurl 和 HTTP CONNECT 代理沿用原设置。保留主机名、证书链校验以及 `SSL_CERT_DIR` 多目录。用 `--bundle` 可对照全量 CA 文件，用 `--close` 可逐请求重连。45 秒的对照中，显式 CA 文件使优化版堆 PSS 回到 1,248 KiB，逐请求重连使连接数从 1 增至 13。

两端共享时，OpenSSL 映射约占探针 PSS 的 2,644 KiB，独占时可接近 4,888 KiB。库版本、页面回收、证书、代理与其他共享进程均影响结果。小体积构建在本机共享条件下达到 5 MiB 目标，无法保证所有机器都达到。
