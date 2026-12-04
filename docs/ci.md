# CI / 审查 / 发版

三份工作流，全部跑 GitHub 托管 runner，公开额度足够本项目使用。

| 文件 | 触发 | 做什么 |
| --- | --- | --- |
| `.github/workflows/ci.yml` | push main、PR、手动 | rustfmt、clippy（ubuntu + windows，`-D warnings`）、test（双平台）、web build（vue-tsc + vite，产物 `web-dist`）、cargo audit（仅提示，不阻塞） |
| `.github/workflows/release.yml` | push tag `v*`、手动 | Linux musl 包（server + cli + relay + web/dist + 配置样例 + nginx 示例，附 sha256）；Windows zip（三个二进制 + web/dist + Tauri NSIS 安装包，附 sha256）；tag 时自动建 Release |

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

Release 附件：`flash-hub-<version>-linux-musl-x86_64.tar.gz`、`flash-hub-<version>-windows-x64.zip` 及对应 `.sha256`。

## 主分支保护（现状：本地防线）

GitHub 免费计划下**私有仓库不提供分支保护 / rulesets**（API 返回 403：Upgrade to GitHub Pro or make this repository public）。因此：

- 已启用版本化钩子 `.githooks/pre-push`：默认拒绝直推 `main`，提示走分支 + PR；临时绕过用 `FLASHHUB_ALLOW_MAIN_PUSH=1 git push origin main`。
- 启用方式（新克隆执行一次）：`git config core.hooksPath .githooks`。
- 升级到 GitHub Pro 后，可直接复用下面的规则（`gh api --method POST repos/<owner>/<repo>/rulesets --input ruleset.json`）：

```json
{
  "name": "main-protection",
  "target": "branch",
  "enforcement": "active",
  "conditions": { "ref_name": { "include": ["~DEFAULT_BRANCH"], "exclude": [] } },
  "bypass_actors": [{ "actor_id": 123456789, "actor_type": "User", "bypass_mode": "always" }],
  "rules": [
    { "type": "deletion" },
    { "type": "non_fast_forward" },
    { "type": "required_linear_history" },
    { "type": "pull_request", "parameters": { "required_approving_review_count": 0, "dismiss_stale_reviews_on_push": true, "require_code_owner_review": false, "require_last_push_approval": false, "required_review_thread_resolution": true, "allowed_merge_methods": ["squash", "merge", "rebase"] } },
    { "type": "required_status_checks", "parameters": { "strict_required_status_checks_policy": true, "do_not_enforce_on_create": false, "required_status_checks": [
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
