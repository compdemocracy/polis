// What the file-server and the static asset deploy get.
import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { clientErrorPrelude } from "../build.mjs";

const here = join(dirname(fileURLToPath(import.meta.url)), "..");
const OUT = join(here, "dist", "static", "topic-report");
execFileSync(process.execPath, [join(here, "build.mjs")], { cwd: here, stdio: "pipe" });
const files = readdirSync(OUT);
const read = (name) => readFileSync(join(OUT, name), "utf8");
const script = files.find((f) => /^page\.[0-9a-f]{16}\.js$/.test(f));
const sheet = files.find((f) => /^style\.[0-9a-f]{16}\.css$/.test(f));

test("one page, one script and one sheet, each with its headers", () => {
  assert.deepEqual(files.slice().sort(), ["index.html", "index.html.headersJson", script, script + ".headersJson", sheet, sheet + ".headersJson"].sort());
  assert.deepEqual(JSON.parse(read("index.html.headersJson")), { "Content-Type": "text/html; charset=UTF-8", "Cache-Control": "no-cache" });
  assert.equal(JSON.parse(read(sheet + ".headersJson"))["Content-Type"], "text/css; charset=UTF-8");
  for (const f of [script, sheet]) assert.match(JSON.parse(read(f + ".headersJson"))["Cache-Control"], /max-age=31536000/);
  assert.ok(read("index.html").includes(`"/static/topic-report/${script}"`) && read("index.html").includes(`"/static/topic-report/${sheet}"`));
  assert.doesNotMatch(read("index.html"), /\{\{/);
});

test("nothing is loaded from another host, and no host is named but the repository the texts' instructions are linked in", () => {
  // The how page links each model-written step to the file of github.com/compdemocracy/polis that wrote it: a link, never a load.
  for (const f of [script, sheet]) assert.ok(!/https?:/.test(read(f).split("https://github.com/compdemocracy/polis/blob").join("")), f);
  assert.ok(!/@import|url\((?!#)/i.test(read(sheet)));
  assert.doesNotMatch(read("index.html").replace(/<script>[\s\S]*?<\/script>/, ""), /https?:/);
  assert.ok(!/pol\.is/.test(read(script)));
});

test("the client error reporter is in the head, before the sheet and the script", () => {
  const html = read("index.html");
  const install = html.indexOf('window.PolisClientErrors.install({"client":"report"');
  assert.ok(install > 0 && install < html.indexOf("<link") && install < html.indexOf('<script src="'));
  const commit = "0123456789abcdef0123456789abcdef01234567";
  assert.ok(clientErrorPrelude({ GIT_HASH: commit }).includes(`"build":"${commit}"`));
  assert.ok(!clientErrorPrelude({ GIT_HASH: "unknown" }).includes('"build"'));
});

test("the sheet: a white ground, nothing under 13 px, nothing translucent", () => {
  const css = readFileSync(join(here, "src", "style.css"), "utf8");
  assert.match(css, /--ground: #fff;/);
  for (const [, size] of css.matchAll(/font(?:-size)?:\s*(?:[0-9]+ )?([0-9.]+)px/g)) assert.ok(+size >= 13, size);
  assert.doesNotMatch(css, /opacity|rgba\(|hsla\(/);
});

test("blocs entry uses the same build and error reporting with separate hashed assets", () => {
  const dir=join(here,'dist','static','blocs');const files=readdirSync(dir);
  const html=readFileSync(join(dir,'index.html'),'utf8');
  assert.equal(files.length,6);assert.match(html,/PolisClientErrors.install/);assert.match(html,/\/static\/blocs\/page\.[a-f0-9]+\.js/);
  const js=readFileSync(join(dir,files.find((f)=>/^page\..*\.js$/.test(f))),'utf8');
  assert.doesNotMatch(js,/https?:/);assert.match(js,/\/api\/v3\/delphi\/blocs/);
});
