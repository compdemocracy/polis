// Run from queue-rs with the db-tests PostgreSQL fixture available.
// nginx uses the shipping vote location. Its two upstreams are reachable
// only on sockets in this run's private directory.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout } from "node:timers/promises";

const dir = mkdtempSync(path.join(tmpdir(), "unlisted-vote-"));
const socket = name => path.join(dir, name + ".sock");
const calls = [];
const node = http.createServer(async (req, res) => {
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  calls.push([req.method, req.url]);
  res.end(Buffer.concat(chunks));
});
const writer = net.createServer(client => {
  const upstream = net.connect(Number(readFileSync(path.join(dir, "writer-port"), "utf8")), "127.0.0.1");
  upstream.on("error", () => client.destroy());
  client.on("error", () => upstream.destroy());
  client.pipe(upstream).pipe(client);
});
let container;
try {
  await Promise.all([["node", node], ["writer", writer]].map(async ([name, server]) => {
    server.listen(socket(name));
    await once(server, "listening");
  }));
  const templates = fileURLToPath(new URL("../../../file-server/nginx/rust-api/", import.meta.url));
  const vote = readFileSync(path.join(templates, "postVotes.location.conf.template"), "utf8");
  const fallback = readFileSync(path.join(templates, "node.location.conf.template"), "utf8")
    .replace('http://server:${API_SERVER_PORT}', 'http://node_fixture');
  writeFileSync(path.join(dir, "nginx.conf"), `pid /tmp/nginx.pid;
events {}
http {
  access_log off;
  client_body_temp_path /tmp/body;
  proxy_temp_path /tmp/proxy;
  fastcgi_temp_path /tmp/fastcgi;
  uwsgi_temp_path /tmp/uwsgi;
  scgi_temp_path /tmp/scgi;
  upstream writer_fixture { server unix:/run/test/writer.sock; }
  upstream node_fixture { server unix:/run/test/node.sock; }
  server {
    listen unix:/run/test/proxy.sock;
    set $polis_api_target writer_fixture;
    set $polis_api_vote_target writer_fixture;
    set $polis_api_plain 1;
    ${vote}
    ${fallback}
  }
}`);
  container = execFileSync("docker", ["run", "--detach", "--network", "none",
    "--user", `${process.getuid()}:${process.getgid()}`, "--volume", `${dir}:/run/test`,
    "--entrypoint", "nginx", "nginx:1.21.5-alpine", "-c", "/run/test/nginx.conf",
    "-g", "daemon off; master_process off;"], { encoding: "utf8" }).trim();
  for (let i = 0; ; i++) {
    const probe = net.connect(socket("proxy"));
    try { await once(probe, "connect"); break; }
    catch (err) { if (i === 99) throw err; await setTimeout(20); }
    finally { probe.destroy(); }
  }
  const test = "post_votes::tests::first_contact::unlisted_exit_revocation_counts_final_handbacks";
  process.env.POLIS_TEST_UNLISTED_PROXY_DIR = dir;
  const features = process.env.POLIS_API_TEST_FEATURES || "db-tests";
  const child = spawn("cargo", ["test", "--locked", "-p", "polis-api", "--features", features,
    "--bin", "polis-api", test, "--", "--exact"], {
    stdio: "inherit",
  });
  assert.equal((await once(child, "exit"))[0], 0);
  assert.deepEqual(calls, [["POST", "/api/v3/votes"]]);
} finally {
  if (container) execFileSync("docker", ["rm", "-f", container], { stdio: "ignore" });
  node.close();
  writer.close();
  rmSync(dir, { recursive: true, force: true });
}
