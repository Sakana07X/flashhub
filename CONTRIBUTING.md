# 贡献指南

先读 [README](README.md) 与 [docs/architecture.md](docs/architecture.md)，再动手。

## 环境

| 组件 | 版本 |
| --- | --- |
| Rust | stable（2024 edition，CI 用 stable） |
| Node | 22（`web/package.json`） |
| SQLite | 由 `sqlx` 内置（bundled），无需系统安装 |
| 桌面端（可选） | Tauri 2 所需系统依赖，仅 Windows 打包用 |

## 本地跑通

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --exclude flash-hub-desktop -- -D warnings
cargo test --workspace --exclude flash-hub-desktop

cd web && npm ci && npm run build
```

服务端本地起：`cp config.example.toml config.toml`，改 `server.token`，再
`cargo run -p flash-hub-server -- --config config.toml`。

## 提交前必须过

1. `cargo fmt --all` 与上面的 clippy（`-D warnings`）零告警。
2. 新增/修改逻辑带测试；数据库改动同时给迁移与回滚说明。
3. 改了 HTTP 形状同步 `docs/api.md`；改了部署同步 `docs/deployment.md`。
4. 前端改动沿用现有设计令牌（`design/tokens.json`、`web/src/theme.ts`、`web/src/glass.css`），保持移动端触控与响应式布局，提交前确认 `cd web && npm run build` 通过。

## 分支与 PR

- 分支名 `<类型>/<主题>`：`feat/relay-outbox`、`fix/ws-reconnect-race`、`chore/ci-release`，主题简明描述改动本身。
- 一个 PR 一件事；描述里给动机、行为变化、验证方式（命令 + 结果）。
- `main` 受保护：必须走 PR 且 CI 全绿（rustfmt / clippy 双平台 / test 双平台 / web build）。
- 合并用 squash；commit 与 diff 里不要带密钥、内网 IP、个人绝对路径。

## 代码风格

- 错误处理：服务端用 `anyhow::Result`，核心库用 `thiserror`；请求路径上不要 `unwrap()`。
- 时间统一 UTC 存库，本地时区只在展示层换算。
- SQL 一律参数化；迁移只增不改，放在各 crate 的 `migrations/`。
- 加依赖前看体积与许可证；GPL/AGPL 依赖先讨论。
- 前端沿用现有设计令牌（`web/src/theme.ts`、`glass.css`），不要另起配色。

## 行为准则

参与即视为同意 [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)。

## 安全问题

见 [SECURITY.md](SECURITY.md)，不要公开提 Issue。
