// 删除本 bot 的旧评论后重新发一条（避免 PR 上堆叠）。
// 用法: node post-review.mjs <body.md> <marker>
import fs from "node:fs";

const [bodyFile, marker = "<!-- flashhub-ci-review -->"] = process.argv.slice(2);
const token = process.env.GH_TOKEN;
const repo = process.env.GH_REPO;
const pr = process.env.PR_NUMBER;

if (!token || !repo || !pr) {
  console.log("缺少 GH_TOKEN / GH_REPO / PR_NUMBER，跳过评论");
  process.exit(0);
}

const headers = {
  Authorization: `Bearer ${token}`,
  Accept: "application/vnd.github+json",
  "User-Agent": "flashhub-ci",
  "X-GitHub-Api-Version": "2022-11-28",
};

const api = `https://api.github.com/repos/${repo}`;
let body = "";
try {
  body = fs.readFileSync(bodyFile, "utf8");
} catch {
  body = "审查脚本没有产出报告。";
}
if (body.length > 60000) body = body.slice(0, 60000) + "\n\n…（截断）";

try {
  const listed = await fetch(`${api}/issues/${pr}/comments?per_page=100`, { headers });
  const comments = listed.ok ? await listed.json() : [];
  for (const c of Array.isArray(comments) ? comments : []) {
    if (typeof c.body === "string" && c.body.includes(marker)) {
      await fetch(`${api}/issues/comments/${c.id}`, { method: "DELETE", headers });
    }
  }
  const res = await fetch(`${api}/issues/${pr}/comments`, {
    method: "POST",
    headers,
    body: JSON.stringify({ body: `${marker}\n${body}` }),
  });
  console.log(res.ok ? "评论已发布" : `评论失败: HTTP ${res.status}`);
} catch (e) {
  console.log(`评论异常: ${e instanceof Error ? e.message : e}`);
}
