## 做了什么

<!-- 一两句，说明行为变化而不是文件列表 -->

## 为什么

<!-- Closes #123；或说明动机 -->

## 怎么验证

```sh
# 命令 + 关键输出
```

## 检查清单

- [ ] `cargo fmt --all --check` 通过
- [ ] `cargo clippy --workspace --all-targets --exclude flash-hub-desktop -- -D warnings` 零告警
- [ ] `cargo test --workspace --exclude flash-hub-desktop` 通过
- [ ] `cd web && npm run build` 通过（改了前端）
- [ ] 改了 API 形状 → 同步 `docs/api.md`
- [ ] 没有提交密钥、内网 IP、个人绝对路径
