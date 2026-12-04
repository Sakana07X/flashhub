// rustfmt --check 的 diff 输出 → GitHub 行内注解 + Markdown。
import fs from "node:fs";

const [input, output] = process.argv.slice(2);
if (!input) {
  console.error("用法: node annotate-fmt.mjs <fmt.txt> [report.md]");
  process.exit(2);
}

let text = "";
try {
  text = fs.readFileSync(input, "utf8");
} catch {
  text = "";
}

const files = new Map();
const re = /^Diff in (.+?):(\d+):/;
for (const line of text.split(/\r?\n/)) {
  const m = line.match(re);
  if (!m) continue;
  const file = m[1]
    .replace(/^\\\\\?\\/, "")
    .replace(/\\/g, "/")
    .replace(/\/{2,}/g, "/")
    .replace(/^.*?(crates\/|web\/|scripts\/)/, "$1");
  const at = Number(m[2]);
  if (!files.has(file)) files.set(file, new Set());
  files.get(file).add(at);
}

const rows = [];
for (const [file, ats] of files) {
  const sorted = [...ats].sort((a, b) => a - b);
  for (const at of sorted) console.log(`::warning file=${file},line=${at},title=rustfmt::cargo fmt 会重排这里`);
  rows.push(`| \`${file}\` | ${sorted.join(", ")} |`);
}

const out = output || "fmt-report.md";
const body = rows.length
  ? ["### rustfmt 审查", "", `${files.size} 个文件不符合 fmt`, "", "| 文件 | 行 |", "| --- | --- |", ...rows, ""].join("\n")
  : ["### rustfmt 审查", "", "格式一致 ✅", ""].join("\n");
fs.writeFileSync(out, body);
