# 在公网部署 EPICYCLE

这个配置适合一台运行 systemd 的 Debian 或 Ubuntu 服务器。浏览器和探针访问同一个 HTTPS 域名。Nginx 处理 TLS 和限流，Rust 服务在服务器回环地址的 4188 端口提供应用。生产状态目录独立于本地预览，初始拓扑为空。站点显示名为 EPICYCLE，服务账户、目录和 systemd 单元沿用 `linkscope`。

## 构建

在与目标机器架构和系统库兼容的 Linux 环境中安装 Rust stable 和 Cargo。从仓库根目录构建，SQLite 随程序编译。构建机可安装以下开发包。

```sh
sudo apt-get install build-essential pkg-config libssl-dev libcurl4-openssl-dev zlib1g-dev
cargo build --locked --release --workspace
ldd target/release/linkscope-server
ldd target/release/linkscope-agent
ldd target/release/linkscope-watchdog
```

将各自的可执行文件复制到对应主机，按 `ldd` 结果安装兼容的运行库（包括 OpenSSL，使用系统 libcurl 构建时还需要 libcurl）。三个程序均可独立运行。无需安装 Rust、Python、Waitress 或独立数据库服务。面板仍需原样复制 `dist/`。独立检查见[通知说明](notifications.md)。

内存较小的探针机建议单独执行 `cargo build --locked --profile probe -p linkscope-agent --features curl/static-curl`，下文安装探针时使用 `target/probe/linkscope-agent`。此构建对探针及其依赖做体积优化，编译耗时可能增加。指定该特性可在已安装系统 libcurl 开发包的构建机上使用随包编译的 libcurl，配合 Linux OpenSSL 按需读取证书目录。系统 libcurl 沿用原信任设置。实际 PSS 还受系统库共享情况影响，见[本地测量](../docs/performance.md)。

## 从 Python 版本升级

先停止旧面板，按下文备份完整状态目录。保留现有环境文件、服务账户、Nginx 和 `dist/`。将 `linkscope-server` 安装到 `/opt/linkscope/`，替换 `linkscope.service`，执行 `systemctl daemon-reload` 后再启动服务。已有管理员账号可直接使用。面板继续读取原来的 SQLite、`tokens/` 和 `notifications.json`，首次打开旧库时会按原有规则迁移测量版本并补录在线分钟。不要让新旧服务同时写入同一状态目录。回退前先停新服务，恢复备份和原单元。

可逐台替换探针，保留节点 ID、凭据和 URL。切换探针时沿用原有网卡，显式指定网卡时继续传入 `--nic`。同次开机、同一网卡的字节计数会沿用此前的计量基线。独立检查保留自己的凭据、状态和服务名称。

## 安装面板

先将域名解析到服务器，并准备这个域名的证书和私钥。下列命令从仓库根目录运行，假设安装路径为 `/opt/linkscope`。首次部署时创建服务账户。

```sh
sudo apt-get install ca-certificates nginx
sudo useradd --system --user-group --home-dir /var/lib/linkscope --shell /usr/sbin/nologin linkscope
sudo install -d /opt/linkscope /etc/linkscope
sudo install -d -o linkscope -g linkscope -m 0700 /var/lib/linkscope
sudo cp -a dist /opt/linkscope/
sudo install -m 0755 target/release/linkscope-server /opt/linkscope/linkscope-server
sudo -u linkscope /opt/linkscope/linkscope-server --state /var/lib/linkscope password admin
```

在 `/etc/linkscope/panel.env` 写入浏览器实际访问的来源。例如下面这一行，自定义端口也需写入。

```ini
LINKSCOPE_ORIGIN=https://monitor.example.com
```

要固定显示 **Zhejiang Telecom** 和 **Zhejiang Unicom** 两个入口，在同一文件加一行 `LINKSCOPE_FIXED_INGRESS=zhejiang`。已部署的面板需重启 `linkscope.service`。把能执行 `ping` 的主机探针设为线路首跳后，它会自动领取两个地区反测任务。探针无需读取连接跟踪表。

`admin` 可看完整接入 IP、维护配置和改链。要创建只读账号，运行同一条设置密码命令，把 `admin` 改成 `viewer`。密码在终端交互输入。再次运行会更改该账号密码并使该账号的已有会话立即失效。登录会话最长 12 小时，点击 **Sign out** 会立即撤销当前会话。

```sh
sudo install -m 0644 deploy/linkscope.service /etc/systemd/system/
sudo install -m 0644 deploy/nginx.conf /etc/nginx/conf.d/linkscope.conf
sudoedit /etc/nginx/conf.d/linkscope.conf
sudo systemctl daemon-reload
sudo systemctl enable --now linkscope
sudo nginx -t && sudo systemctl reload nginx
```

在 Nginx 配置中替换示例域名和证书路径。浏览器打开配置的 HTTPS 域名，从右上角「⋯」选择 **Sign in**，使用 `admin` 登录。已登录只读账号时，选择 **Admin sign-in**。管理员可以从同一菜单进入 **Administration** 管理拓扑，或打开 **Notifications** 配置 [Telegram 通知](notifications.md)。

登录接口按请求方 IP 限流，Nginx 的面板访问日志只记录路径、状态码、方法和耗时。使用已有反向代理时，保留原始 Host（含非默认端口），开启 HTTPS 并对登录接口限速。公网入口应转发到 4188 的鉴权服务。本地预览命令面向开发环境。

匿名访客和只读账号均可查看拓扑、指标和历史。服务端对接入 IP 使用带密钥的标识，隐藏配置中的节点探测地址、TCP 端口、测试代理及测试 URL。自行填写的节点名称、地区和服务商会公开展示。

## 接入第一台真实主机

在管理后台的 **Nodes** 中点「＋」，将 **Type** 设为 **Probe**，填写名称和 ID，点 **Create**。以下示例使用节点 ID `hk-01`。每个 ID 只运行一个探针，升级时先停止对应的旧进程。

### 后台 Setup 中的 Python 提示

前端 `dist/admin.js` 保留了原有安装文案。本地预览下 **Run in project root** 复制出的命令以 `python3 probes/agent.py` 开头。使用 Rust 版时，将这部分替换为 `./target/release/linkscope-agent`，保留节点 ID、凭据路径和面板地址。若更改过面板的 `--state`，也要相应调整凭据路径。

```sh
./target/release/linkscope-agent --id hk-01 --token-file .local-state/tokens/hk-01 --url http://127.0.0.1:4186
```

公网模式下 **Setup** 的提示仍列出 Python 3.10+ 和 `/opt/linkscope/probes`。Rust 探针只需安装下方的可执行文件和新版服务单元，原有 **Get token**、**Save token** 和 **Start** 三步命令可继续使用。

### 安装 Linux 探针

在与目标架构和系统库兼容的环境中运行 `cargo build --release -p linkscope-agent`。将构建出的二进制文件和服务单元复制到探针机，下面以保留相对路径为例。用 `ldd` 核对目标机上所需的动态库。探针从 `/proc` 和 `/sys` 读取主机指标，使用 `timeout` 限制外部命令时长。

```sh
sudo apt-get install ca-certificates coreutils iputils-ping
ldd target/release/linkscope-agent
sudo install -d /opt/linkscope /etc/linkscope
sudo install -m 0755 target/release/linkscope-agent /opt/linkscope/linkscope-agent
sudo install -m 0644 deploy/linkscope-agent@.service /etc/systemd/system/
sudo systemctl daemon-reload
```

1. 通过 SSH 等加密通道将面板机的 `/var/lib/linkscope/tokens/hk-01` 分发到探针机的 `/etc/linkscope/tokens/hk-01`，只分发该节点自己的文件。由 root 持有，权限设为 0600，systemd 用 `LoadCredential` 将凭据交给非特权进程。
2. 运行 **Start** 命令，或在探针机的 `/etc/linkscope/probe.env` 写入 `LINKSCOPE_URL=https://monitor.example.com`，再执行下面的命令。只有回环地址允许 HTTP。若需通过现有 SOCKS5 代理访问面板，在同一文件另写一行 `LINKSCOPE_CONTROL_PROXY=socks5h://127.0.0.1:1081`。代理仅用于任务拉取和上报，分段测量仍从探针直连。

使用内网 HTTPS 入口时，探针支持沿用 `SSL_CERT_FILE` 和 `SSL_CERT_DIR`。后者指向按 OpenSSL 证书哈希命名的信任目录，多个目录用冒号分隔。直接使用 IP 上报时，服务端证书的备用名称须包含该 IP。

```sh
sudo systemctl enable linkscope-agent@hk-01
sudo systemctl restart linkscope-agent@hk-01
sudo journalctl -u linkscope-agent@hk-01 -n 20 --no-pager
```

探针只主动上报，无需开放入站端口。收到心跳后，**Nodes** 列表中该主机显示 **Online**，总览的节点详情显示网卡速率。分段测量先在 **Nodes** 填写对端的 **IP or hostname**，使用 TCP 时还需 **TCP port**。再在 **Links** 中选择 **Method** 和 **Measure from**。面板按 **Routes** 中的路径汇总各段延迟，启用固定入口时还会计入所选运营商的反测。

### 验证非特权 ICMP

ICMP 分段和浙江双入口反测都依赖非特权 `ping`。服务单元启用 `NoNewPrivileges`。用与服务相同的组权限，在非特权账户下检查回环探测。

```sh
id -G
sysctl net.ipv4.ping_group_range
setpriv --no-new-privs ping -n -c 1 -W 1 127.0.0.1
```

服务至少一个组的 GID 应在允许范围内。`1 0` 代表范围为空。`DynamicUser` 的主组可能随重启变化，可按主机策略为探针选定允许范围内的专用静态组，通过 systemd 覆盖配置的 `[Service]` 段添加 `SupplementaryGroups=组名`。保留 `NoNewPrivileges` 和非特权运行方式。权限不足时探针每次启动只警告一次，ICMP 结果显示未知，TCP 和心跳仍可正常工作。

轮换主机或测试端凭据时，在面板机运行以下命令，重新分发生成的文件，然后重启对应探针服务。命令只输出文件位置。

```sh
sudo -u linkscope /opt/linkscope/linkscope-server --state /var/lib/linkscope rotate hk-01
```

## 来自不同地点的接入记录

采集家庭或移动客户端连接记录时，每个日志或连接适配器使用独立身份。先在 **Routes** 建好线路，例如名称为 **Hong Kong**、ID 为 `hk-main` 的线路，再按 ID 为适配器授权。

```sh
sudo -u linkscope /opt/linkscope/linkscope-server --state /var/lib/linkscope allow-access home --route hk-main
sudo -u linkscope /opt/linkscope/linkscope-server --state /var/lib/linkscope allow-access mobile --route hk-main
```

把各自的 `tokens/access.home` 和 `tokens/access.mobile` 分发给对应适配器。以 `access.home` 为例，它用自己的 Bearer 凭据读取 `GET /api/v1/tasks?reporter=access.home`，取得授权线路的 `profiles`。向 `POST /api/v1/reports` 提交自己的 `sessions` 和 `routeVersions` 完整快照。空快照只清空该采集端。采集端凭据只允许会话上报，不返回线路测试代理。后台自动创建的主机探针采集网卡指标，具体代理软件的连接、地区和分线路流量需要由相应适配器提供。

再次运行 `allow-access` 可替换授权范围，多个线路重复写 `--route`。运行 `revoke-access home` 可撤销该采集端的凭据和当前快照。IPv4 和 IPv6 的历史样本及接入缓存保留 24 小时。

## 备份与恢复

公网状态目录包含账号校验值、探针凭据、接入标识密钥、拓扑、流量与历史。可在维护窗口暂停服务做完整备份，归档使用仅所有者可读的权限，转存到受保护的位置。

```sh
sudo systemctl stop linkscope
sudo sh -c 'umask 077; tar -czf "/var/backups/linkscope-$(date +%Y%m%d-%H%M%S).tar.gz" -C /var/lib linkscope'
sudo systemctl start linkscope
```

恢复演练时解压到单独的空目录，以服务账户打开该目录，用 `PRAGMA quick_check` 检查数据库，核对拓扑和 `tokens/`，再用独立回环端口及 HTTPS 测试站点验证登录、上报。恢复到新主机后重设面板账号密码可撤销归档中保存的旧会话。证书、反向代理配置和两个环境文件按服务器现有备份方式保存。

## 调整现有数据库的页大小

新库默认使用 2 KiB 页。以下可选离线维护工具需要 Python 3。已有实例可在维护时停止面板服务，用下面的工具备份数据库并调整页大小。备份应放在受限目录中，每次使用新文件名。迁移会验证备份、检查数据库完整性并恢复 WAL。

```sh
sudo systemctl stop linkscope.service
sudo python3 deploy/resize_sqlite.py --state /var/lib/linkscope --backup /var/backups/linkscope-before-2k.sqlite3
sudo systemctl start linkscope.service
```

要恢复原页大小，在相同的维护步骤中指定 `--page-size 4096`（或原值）和另一个备份文件名。工具会重排当时的数据库，保留迁移后收到的测量与用量。
