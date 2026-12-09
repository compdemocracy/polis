// The built page with a document from a file, to look at it without a server:
//
//   npm run build && node tools/serve.mjs [<document.json>] [--port 4790]
//
// http://127.0.0.1:4790/report_polis2_beta/2fixture and the addresses under it,
// and http://127.0.0.1:4790/collective_statements_polis2_beta/2fixture.
// Without a document the route answers 404, as when it is off.
import { createServer } from "node:http";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";

const dist = join(dirname(fileURLToPath(import.meta.url)), "..", "dist");
const args = process.argv.slice(2);
const at = args.indexOf("--port");
const port = at < 0 ? 4790 : Number(args.splice(at, 2)[1]);
const [report] = args;
const API = { "/api/v3/delphi/topicReport": report };

createServer((request, response) => {
  const { pathname } = new URL(request.url, "http://localhost");
  const send = (status, type, body) => response.writeHead(status, { "Content-Type": type }).end(body);
  if (API[pathname]) return send(200, "application/json", readFileSync(API[pathname]));
  if (pathname.startsWith("/report_polis2_beta/") || pathname.startsWith("/collective_statements_polis2_beta/")) return send(200, "text/html; charset=UTF-8", readFileSync(join(dist, "static/topic-report/index.html")));
  const file = join(dist, normalize(pathname));
  if (!file.startsWith(dist) || !existsSync(file + ".headersJson")) return send(404, "text/plain", "Not Found");
  return send(200, JSON.parse(readFileSync(file + ".headersJson", "utf8"))["Content-Type"], readFileSync(file));
}).listen(port, "127.0.0.1", () => console.log(`http://127.0.0.1:${port}/report_polis2_beta/2fixture`));
