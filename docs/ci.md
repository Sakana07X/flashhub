# CI / 审查 / 发版

四份工作流，全部跑 GitHub 托管 runner，公开额度足够本项目使用。

| 文件 | 触发 | 做什么 |
| --- | --- | --- |
| `.github/workflows/ci.yml` | push main、PR、手动 | rustfmt、clippy（ubuntu + windows，`-D warnings`）、test（双平台）、web build（vue-tsc + vite，产物 `web-dist`）、cargo audit（仅提示，不阻塞） |
| `.github/workflows/review.yml` | PR 打开/更新 | clippy、rustfmt、vue-tsc 结果转成行内注解，合并成一条可覆盖的 PR 评论 |
| `.github/workflows/architecture.yml` | `crates/**`、`Cargo.toml`、`Cargo.lock` 变更、手动 | 用 `cargo-depgraph` + `dot` 重画 crate 依赖图，强制推送到 `arch-diagram` 分支（README 用 raw 链接引用），默认分支不受影响 |
| `.github/workflows/release.yml` | push tag `v*`、手动 | Linux musl 包（server + cli + relay + web/dist + 配置样例 + nginx 示例，附 sha256）；Windows 服务端便携包 zip（server + cli + relay + web/dist + 配置样例，附 sha256）；Windows 桌面端 NSIS 安装包（配置签名密钥时附 `.sig` 与 `latest.json`）；tag 时自动建 Release，Release 说明顶部附产物对照表 |

## 本地复现

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --exclude flash-hub-desktop -- -D warnings
cargo test --workspace --exclude flash-hub-desktop
cd web && npm ci && npm run build
```

桌面端（`flash-hub-desktop`）依赖 Tauri 系统库，CI 的 lint/test 明确排除；发版 job 单独在 Windows 上打 NSIS 包。

## 可选 secret

- 其它都用内置 `GITHUB_TOKEN`。

## 发版

```sh
git tag v0.1.1 && git push origin v0.1.1
```

Release 附件：

- Linux 服务端：`flash-hub-<version>-linux-musl-x86_64.tar.gz` 及 `.sha256`。
- Windows 服务端：`flash-hub-server-<version>-windows-x64.zip` 及 `.sha256`（服务端便携包，不含桌面端安装包）。
- Windows 桌面端：`flashhub_<version>_x64-setup.exe`（NSIS 安装包）；配置 `TAURI_SIGNING_PRIVATE_KEY` 签名密钥时另附签名文件 `.sig` 与 `latest.json`，未配置密钥时仅产出安装包本身。

两类 Windows 产物不要混用：`*_x64-setup.exe` 是桌面客户端，`flash-hub-server-*-windows-x64.zip` 是服务端便携包。

## 主分支保护（已启用 ruleset）

仓库于 2026-12-05 转为公开，免费计划下可用带 ruleset 的分支保护（私有仓库该功能需要 Pro，API 会返回 403）。现网生效的是 ruleset `main protection`（target 为 `~DEFAULT_BRANCH`）：

- 禁止删除分支、禁止非快进推送、要求线性历史（squash / rebase）。
- 所有改动必须经 PR，且评审线程需全部 resolved。
- 六个必需状态检查 strict 模式：`rustfmt`、`clippy (ubuntu-24.04)`、`clippy (windows-latest)`、`test (ubuntu-24.04)`、`test (windows-latest)`、`web build`。
- 仓库所有者（`bypass_actors`）以 `always` 模式豁免，紧急时可直推。

- 本地 `.githooks/pre-push` 兜底已随本规则启用而移除，`core.hooksPath` 已清空；新克隆无需任何额外配置。

复现方式（`gh api --method POST repos/<owner>/<repo>/rulesets --input ruleset.json`），实际生效的 JSON：

```json
{
  "name": "main protection",
  "target": "branch",
  "enforcement": "active",
  "conditions": { "ref_name": { "include": ["~DEFAULT_BRANCH"], "exclude": [] } },
  "bypass_actors": [{ "actor_id": 123456789, "actor_type": "User", "bypass_mode": "always" }],
  "rules": [
    { "type": "deletion" },
    { "type": "non_fast_forward" },
    { "type": "required_linear_history" },
    { "type": "pull_request", "parameters": { "required_approving_review_count": 0, "dismiss_stale_reviews_on_push": true, "require_code_owner_review": false, "require_last_push_approval": false, "required_review_thread_resolution": true } },
    { "type": "required_status_checks", "parameters": { "strict_required_status_checks_policy": true, "do_not_enforce_on_create": true, "required_status_checks": [
      { "context": "rustfmt" },
      { "context": "clippy (ubuntu-24.04)" },
      { "context": "clippy (windows-latest)" },
      { "context": "test (ubuntu-24.04)" },
      { "context": "test (windows-latest)" },
      { "context": "web build" }
    ] } }
  ]
}
```

同样内容可用界面：Settings → Rules → Rulesets → New branch ruleset，勾选上述规则并把 `~DEFAULT_BRANCH` 设为目标。
