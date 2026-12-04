// 把 cargo clippy 的 JSON 输出转成 GitHub 行内注解 + Markdown 汇总。
// 用法: node annotate-clippy.mjs <clippy.json> <report.md>
import fs from "node:fs";

const [input, output] = process.argv.slice(2);
if (!input) {
  console.error("用法: node annotate-clippy.mjs <clippy.json> [report.md]");
  process.exit(2);
}

let text = "";
try {
  text = fs.readFileSync(input, "utf8");
} catch {
  console.log("::warning title=clippy::没有拿到 clippy 输出（编译可能已失败）");
}

const seen = new Set();
const rows = [];
let errors = 0;
let warnings = 0;

for (const raw of text.split(/\r?\n/)) {
  const line = raw.trim();
  if (!line.startsWith("{")) continue;
  let msg;
  try {
    msg = JSON.parse(line);
  } catch {
    continue;
  }
  if (msg.reason !== "compiler-message" || !msg.message) continue;
  const m = msg.message;
  const level = m.level === "error" ? "error" : m.level === "warning" ? "warning" : null;
  if (!level) continue;
  const code = (m.code && m.code.code) || "clippy";
  const spans = Array.isArray(m.spans) ? m.spans : [];
  const span = spans.find((s) => s.is_primary) || spans[0];
  if (!span) continue;
  const key = span.file_name + ":" + span.line_start + ":" + m.message;
  if (seen.has(key)) continue;
  seen.add(key);
  const file = String(span.file_name)
    .replace(/\\/g, "/")
    .replace(/\/{2,}/g, "/")
    .replace(/^.*?(crates\/|web\/|scripts\/)/, "$1");
  const message = String(m.message).replace(/\r?\n/g, " ").slice(0, 500);
  if (level === "error") errors++;
  else warnings++;
  console.log(`::${level} file=${file},line=${span.line_start},col=${span.column_start},title=${code}::${message}`);
  rows.push(`| \`${file}:${span.line_start}\` | ${level} | \`${code}\` | ${message.replace(/\|/g, "\\|")} |`);
}

const out = output || "clippy-report.md";
const body = rows.length
  ? ["### clippy 审查", "", `错误 ${errors} 条 / 警告 ${warnings} 条`, "", "| 位置 | 级别 | 规则 | 说明 |", "| --- | --- | --- | --- |", ...rows, ""].join("\n")
  : ["### clippy 审查", "", "无问题 ✅", ""].join("\n");
fs.writeFileSync(out, body);
if (rows.length) console.log(`\n共 ${errors} 错误 / ${warnings} 警告`);
