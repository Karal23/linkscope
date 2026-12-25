# Telegram 通知

登录管理后台，打开「Notifications」，填写 Bot Token 和 Chat ID 并保存。私聊需先向机器人发送 `/start`，论坛群组可另外填写话题 ID。「Send test」会向已保存的聊天发送真实消息，不受通知总开关或维护静默影响，每 30 秒最多一次。

通知不需要浏览器在线，也不改变探针任务、探测频率或监听端口。所有 Telegram 请求由面板主动通过 HTTPS 发出。Token 不会回传浏览器、写入投递记录或包含在错误提示中；配置保存在面板状态目录的 `notifications.json`，权限为 `0600`，须与数据库一样纳入私密备份，不能提交到仓库。

## 默认规则

| 事件 | 通知条件 | 恢复条件 |
| --- | --- | --- |
| 探针失联 | 已有心跳的主机 60 秒没有新心跳 | 心跳持续正常 30 秒 |
| TCP 链路异常 | 连续 3 轮测量异常，包括超时或连接失败 | 连续 3 轮正常 |
| 固定入口 ICMP | 沿用面板规则：5 轮中 3 轮有丢包，或一轮全丢；连续两轮全丢升级 | 连续 3 轮无丢包 |
| 延迟升高 | 超过历史基线的 1.5 倍且至少高 5 ms，持续 180 秒 | 回落并持续 60 秒 |
| 测量缺失 | 已派发且目标完整的任务 90 秒没有新结果 | 收到新的结果；若仍失败，链路异常另行保持 |
| 流量余额 | 每账期剩余 20%、10%、5% 各提醒一次 | 不发恢复消息；不限额或用量未知不提醒 |

时间与连续轮数可在后台调整。延迟基线不足时不发延迟升高通知。探针失联只代表面板收不到心跳，不能据此断定主机宕机。缺测也不会被当作链路恢复。

共享链路只发一条通知，并列出受影响线路。探针失联时，依赖该探针的缺测和链路通知会合并到探针通知。持续异常不会每轮重复发送；确认恢复后发送持续时长。更改任务版本或删除任务会取消旧任务的待发通知。

在「Muted links」中选择某一段并保存，可关闭该段的异常、升级和恢复通知，包括丢包、连接失败、延迟升高和缺测；待发通知也会取消。探测任务、拓扑状态和历史记录保持不变，通知页的当前异常会标记「Muted」。主机失联、流量余额及其他链路不受影响。「Unmute」并保存后，按当前状态重新判断，不补发静默期间已恢复的异常。

维护静默期间继续检测，结束后只发送仍存在且未通知的异常，期间已恢复的异常不会补发。发送前已恢复的待发异常会取消，避免积压后刷屏。投递失败会按退避时间重试，遵守 Telegram 的限流等待，最多尝试 6 次，记录保留 30 天。网络中断发生在 Telegram 接收消息之后、回执到达之前时，重试可能出现重复消息。

## 独立检查

面板所在机器停机时，面板本身无法通知。可在另一台能访问面板和 Telegram 的 Linux 机器运行独立检查程序：

1. 在与目标机兼容的 Linux 构建环境中，从仓库根目录运行 `cargo build --locked --release -p linkscope-notify --bin linkscope-watchdog`。将 `target/release/linkscope-watchdog` 安装到目标机的 `/opt/linkscope-watchdog/linkscope-watchdog`，目录和可执行文件均为 root 所有，权限 `0755`。目标机需安装系统 CA 证书和构建产物依赖的动态库，可用 `ldd` 核对。
2. 创建 `/etc/linkscope-watchdog/telegram.json`，目录 `0700`、文件 `0600`，只允许 root 读取：

   ```json
   {
     "origin": "https://monitor.example.com",
     "token": "填写 Bot Token",
     "chatId": "填写聊天 ID",
     "topicId": null
   }
   ```

3. 确认 `origin` 指向面板最终的 HTTPS 来源。健康接口应直接返回 HTTP 200，独立检查不会跟随重定向。将 `deploy/linkscope-watchdog.service` 放到 `/etc/systemd/system/`，执行 `systemctl daemon-reload` 和 `systemctl enable --now linkscope-watchdog`。

服务使用 systemd 动态用户和凭据目录运行，每 15 秒读取轻量健康接口 `/api/v1/health`，只返回时间、主机数量和最新上报时间。连续不可访问 60 秒才通知；有主机探针的面板超过两分钟没有新数据，也视为检查异常。连续正常 30 秒后通知恢复。状态保存在 `/var/lib/linkscope-watchdog/`，重启后继续去重。独立检查只会主动访问面板和 Telegram，不开放端口，不持有面板管理员密码或 SSH 凭据。

独立检查的机器人配置与面板分别保存。更换 Token 或聊天 ID 时需同时更新此文件，并重启 `linkscope-watchdog`。面板中的维护静默只影响面板通知；计划停机期间可暂时停止独立检查服务，维护结束后再启动。

从 Python 版本迁移时，停止旧服务，保留原凭据和状态文件，替换程序和服务单元后重新加载 systemd 并启动。新版本沿用 `--config` 和 `--state`，同一状态文件只供一个实例使用。

停用独立检查时执行 `systemctl disable --now linkscope-watchdog`，删除其 service 文件后 `systemctl daemon-reload`。程序、凭据和状态目录在确认不再使用后可分别移除，原有面板和探针不受影响。

## 本地回归验证

验证时不要使用真实凭据、生产状态或真实节点，不要点击「Send test」或运行 `linkscope-watchdog --test`。这两种操作都会发送真实通知。以下测试使用临时 SQLite 数据库、模拟发送器和回环健康接口。Python 3 仅用于重放旧版测试中的快照并比对通知结果。

```sh
cargo test --locked -p linkscope-notify
```
