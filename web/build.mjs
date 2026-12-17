// Builds the new chat view into ../src/assets/chat.js, which is committed:
// `cargo build` needs no Node. CI checks that it is what this makes.
import { build } from "esbuild";
import fs from "node:fs";
import path from "node:path";

const out = "../src/assets/chat.js";
const { metafile } = await build({
  entryPoints: ["chat.jsx"],
  bundle: true,
  minify: true,
  format: "iife",
  target: "es2020",
  jsx: "automatic",
  charset: "utf8",
  legalComments: "none",
  define: { "process.env.NODE_ENV": '"production"' },
  outfile: out,
  metafile: true,
});

// The licenses of what went in, for /static/chat-licenses.txt.
const dirs = new Set();
for (const f of Object.keys(metafile.inputs)) {
  const i = f.lastIndexOf("node_modules/");
  if (i < 0) continue;
  const p = f.slice(i + 13).split("/");
  dirs.add(f.slice(0, i + 13) + (p[0].startsWith("@") ? p.slice(0, 2).join("/") : p[0]));
}
let text = "What blackthorn's new chat view (/static/chat.js) is made with.\n";
for (const d of [...dirs].sort()) {
  const pkg = JSON.parse(fs.readFileSync(path.join(d, "package.json"), "utf8"));
  const file = fs.readdirSync(d).find((f) => /^licen[cs]e/i.test(f));
  text += `\n${"=".repeat(72)}\n${pkg.name} ${pkg.version} (${pkg.license})\n\n`;
  text += file ? fs.readFileSync(path.join(d, file), "utf8").replace(/\r/g, "").trim() + "\n" : `License: ${pkg.license}\n`;
}
fs.writeFileSync("../src/assets/chat-licenses.txt", text);
console.log(`${out}: ${Math.round(fs.statSync(out).size / 1024)} KB, ${dirs.size} packages`);
