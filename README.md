# Rust WVP 实施方案

目标为数百路规模的视频接入与管理平台：以 GB/T 28181 与核心业务对齐 WVP 主线能力（扩展与专有协议分层按需交付），媒体面继续使用 ZLMediaKit，管理端采用 Shadcn Admin。当前为 M0 本机开发版，支持管理员初始化、登录、退出、SQLite 会话持久化、国标设备登记与搜索。尚未实现 SIP 注册、视频播放、多用户管理或 PostgreSQL 运行模式。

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

服务只监听本机回环地址，管理员初始化面向受信任的单用户开发环境。请勿对外代理。尚未提供登录限速、生产 TLS 配置或密码找回。页面组件取自 Shadcn Admin，许可见 [LICENSE](web/LICENSE-shadcn-admin)。
