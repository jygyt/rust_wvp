# Rust WVP 实施方案

目标为数百路规模的视频接入与管理平台。当前开发版支持管理员初始化、登录、退出、SQLite 会话持久化、国标设备登记与搜索，以及可选的 SIP UDP 注册、心跳和注销。尚未实现目录同步、视频播放、多用户管理或 PostgreSQL 运行模式。

- [架构、容量和实施路线](docs/architecture.md)
- [功能对照和验收清单](docs/parity.md)

首个交付目标（M1）是用主流品牌真实 IPC 和 NVR 跑通注册、目录同步、浏览器多协议播放、多人复用、单连接撤权与停止回收。

管理端采用 [Sa-Token Rust 与 Axum](docs/architecture.md#认证与权限设计)，由业务层补充同角色通道范围联检。

所有页面基于 Shadcn Admin，统一执行 ui-craft 的[设计规范](.ui-craft/brief.md)和[主题与组件参数](.ui-craft/tokens.md)。

## 运行本机版本

在仓库根目录执行以下命令。开发环境使用 Rust 1.100、Node.js 24 和 pnpm 11。

~~~powershell
pnpm --dir web install --frozen-lockfile
pnpm --dir web build
cargo test --locked
cargo run --locked
~~~

打开 [本地管理端](http://127.0.0.1:18080/)，首次访问为 admin 设置密码。没有预置密码。数据库位于 data/wvp.db，测试使用临时目录。前端修改后重新构建即可刷新。开发时也可以另开终端运行 pnpm --dir web dev。

管理端只监听本机回环地址，管理员初始化面向受信任的单用户开发环境。请勿对外代理。尚未提供登录限速、生产 TLS 配置或密码找回。页面组件取自 Shadcn Admin，许可见 [LICENSE](web/LICENSE-shadcn-admin)。

## SIP UDP 联调

管理端固定监听本机 18080。SIP 独立配置，缺少 data/sip.json 时不启动 UDP 监听。以下步骤适用于隔离测试网内的直连设备。

1. 在管理端登记设备名称与 20 位设备编号。将下方示例保存到仓库根目录下的 data/sip.json，替换设备编号和密码。实际摄像机接入时把 127.0.0.1 改为本机在设备网段上的 IPv4 地址。该文件含明文设备密钥，请限制本机访问权限，勿提交到 Git。

~~~json
{
  "listen": "127.0.0.1:5060",
  "platform_id": "34020000002000000001",
  "realm": "3402000000",
  "passwords": {
    "34020000001320000001": ""
  }
}
~~~

2. 每台设备填入独立、非空的 SIP 密码。空密码、无效配置或端口冲突会导致启动失败。重启服务，检查终端输出的 SIP UDP 地址。配置修改后也需重启。
3. 摄像机填入同一平台编号、域、服务器地址和端口，认证用户名使用设备编号，传输方式选 UDP，心跳周期建议 60 秒。当前仅支持直连单 Contact、Digest MD5 无 qop、UTF-8 或 ASCII 心跳。注册挑战有效期 60 秒。
4. 设备列表前台每 10 秒刷新。未配置表示未提供该设备凭据，等待注册表示已配置但尚未注册。注册最长 3600 秒，心跳不延长注册有效期。180 秒无心跳、注册到期或鉴权注销后显示离线。设备源地址或端口变化、服务重启后需要重新注册。

运行 `cargo test --locked sip::tests` 可在回环网卡和临时数据库验证报文往返，无需真实设备。此测试不覆盖厂商固件、TCP、跨网 NAT 和 ZLM。
