// Builds the topic report page.
//
//   node build.mjs
//     dist/static/topic-report/index.html, page.<hash>.js and style.<hash>.css,
//     each with the .headersJson sidecar the file-server and the static asset
//     deploy read. nginx serves index.html at /report_polis2_beta/<report id>
//     and every address under it.
//
// The page is this repository's own code: no library, and the system's font.
import { build, transform } from "esbuild";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const here = dirname(fileURLToPath(import.meta.url));
// The client error reporter: the report client's copy (every copy is the same file).
const REPORTER = join(here, "..", "client-report", "src", "util", "clientErrorReporter.js");
const PRELUDE = join(here, "..", "scripts", "client-error-prelude.cjs");

const YEAR = "no-transform,public,max-age=31536000,s-maxage=31536000";

const hash = (bytes) => createHash("sha256").update(bytes).digest("hex").slice(0, 16);

// Text that is safe inside a <script> element.
const scriptSafe = (text) => text.replace(/<\/(script)/gi, "<\\/$1").replace(/<!--/g, "<\\!--");

// The client error reporter every client installs, inline in the head before
// the sheet and the script, so their load failures are reported too. It
// reports as the report client, as the other report pages do.
export function clientErrorPrelude(env = process.env) {
  const commit = /^[a-f0-9]{40}$/.test(env.GIT_HASH || "") ? env.GIT_HASH : undefined;
  return `<script>${scriptSafe(require(PRELUDE)(REPORTER, "report", commit, "/"))}</script>\n`;
}

function writeWithHeaders(path, bytes, headers) {
  writeFileSync(path, bytes);
  writeFileSync(path + ".headersJson", JSON.stringify(headers));
}

async function buildPage(entry, sheet, publicDir) {
  const PUBLIC_DIR = publicDir;
  const script = await build({
    entryPoints: [join(here, "src", entry)],
    bundle: true,
    write: false,
    format: "iife",
    platform: "browser",
    target: ["es2020"],
    minify: true,
    logLevel: "warning",
  });
  const js = script.outputFiles[0].contents;
  const css = (await transform(readFileSync(join(here, "src", sheet), "utf8"), { loader: "css", minify: true, target: ["es2020"] })).code;

  const out = join(here, "dist", PUBLIC_DIR);
  mkdirSync(out, { recursive: true });
  const jsName = `page.${hash(js)}.js`;
  const cssName = `style.${hash(css)}.css`;
  writeWithHeaders(join(out, jsName), js, { "Content-Type": "application/javascript", "Cache-Control": YEAR });
  writeWithHeaders(join(out, cssName), css, { "Content-Type": "text/css; charset=UTF-8", "Cache-Control": YEAR });
  const html = readFileSync(join(here, "src", "index.html"), "utf8")
    .replace("{{CLIENT_ERRORS}}", () => clientErrorPrelude())
    .replace("{{STYLE_URL}}", () => `/${PUBLIC_DIR}/${cssName}`)
    .replace("{{SCRIPT_URL}}", () => `/${PUBLIC_DIR}/${jsName}`);
  writeWithHeaders(join(out, "index.html"), html, { "Content-Type": "text/html; charset=UTF-8", "Cache-Control": "no-cache" });
  console.log(`wrote dist/${PUBLIC_DIR}: index.html, ${jsName} (${js.length} bytes), ${cssName} (${css.length} bytes)`);
}

async function main() {
  rmSync(join(here, "dist"), { recursive: true, force: true });
  await buildPage("page.js", "style.css", "static/topic-report");
  await buildPage("blocs-page.js", "blocs.css", "static/blocs");
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main().catch((e) => {
    console.error(e);
    process.exit(1);
  });
}
