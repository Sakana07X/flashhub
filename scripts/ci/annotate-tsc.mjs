// vue-tsc / tsc 的 --pretty false 输出 → GitHub 行内注解 + Markdown。
import fs from "node:fs";

const [input, output] = process.argv.slice(2);
if (!input) {
  console.error("用法: node annotate-tsc.mjs <tsc.txt> [report.md]");
  process.exit(2);
}

let text = "";
try {
  text = fs.readFileSync(input, "utf8");
} catch {
  text = "";
}

const rows = [];
let errors = 0;
const re = /^(.+?)\((\d+),(\d+)\): (error|warning) (TS\d+): (.+)$/;
for (const line of text.split(/\r?\n/)) {
  const m = line.trim().match(re);
  if (!m) continue;
  const [, file, lineNo, col, level, code, message] = m;
  errors++;
  console.log(`::${level} file=${file},line=${lineNo},col=${col},title=${code}::${message.replace(/[%\r\n]/g, " ")}`);
  rows.push(`| \`${file}:${lineNo}\` | \`${code}\` | ${message.replace(/\|/g, "\\|")} |`);
}

const out = output || "tsc-report.md";
const body = rows.length
  ? ["### TypeScript 审查", "", `${errors} 条类型错误`, "", "| 位置 | 代码 | 说明 |", "| --- | --- | --- |", ...rows.slice(0, 50), ""].join("\n")
  : ["### TypeScript 审查", "", "类型检查通过 ✅", ""].join("\n");
fs.writeFileSync(out, body);
