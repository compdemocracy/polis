// Run from queue-rs with the db-tests PostgreSQL fixture available.
// Use private Unix sockets by default. Docker VMs without shared sockets
// can use three consecutive loopback ports starting at POLIS_TEST_UNLISTED_PORT.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout } from "node:timers/promises";

const port = Number(process.env.POLIS_TEST_UNLISTED_PORT ?? 0);
assert.ok(Number.isInteger(port) && port >= 0 && port <= 32765);
const dir = mkdtempSync(path.join(tmpdir(), "unlisted-vote-"));
const socket = name => path.join(dir, name + ".sock");
const calls = [];
const node = http.createServer(async (req, res) => {
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  calls.push([req.method, req.url]);
  res.end(Buffer.concat(chunks));
});
let checks = 0;
const writer = net.createServer(client => {
  checks++;
  const upstream = net.connect(Number(readFileSync(path.join(dir, "writer-port"), "utf8")), "127.0.0.1");
  upstream.on("error", () => client.destroy());
  client.on("error", () => upstream.destroy());
  client.pipe(upstream).pipe(client);
});
const bridge = net.createServer(client => {
  const upstream = net.connect(port, "127.0.0.1");
  upstream.on("error", () => client.destroy());
  client.on("error", () => upstream.destroy());
  client.pipe(upstream).pipe(client);
});
let container;
try {
  await Promise.all([["node", node], ["writer", writer]].map(async ([name, server]) => {
    if (port) server.listen(port + (name === "node" ? 1 : 2), "127.0.0.1");
    else server.listen(socket(name));
    await once(server, "listening");
  }));
  const templates = fileURLToPath(new URL("../../../file-server/nginx/rust-api/", import.meta.url));
  const config = createHash("sha256").update("1\n1\n0\n2other\n").digest("hex");
  writeFileSync(path.join(dir, "vote-classify.js"), readFileSync(path.join(templates, "vote-classify.js")));
  const classify = readFileSync(path.join(templates, "vote-classify.conf.template"), "utf8")
    .replace("/etc/nginx/rust-api-templates/", "/run/test/")
    .replace('${RUST_API_WRITERS_UPSTREAM}', "writer_fixture")
    .replace('${VOTE_CONFIG}', config);
  const vote = readFileSync(path.join(templates, "postVotes.location.conf.template"), "utf8");
  const fallback = readFileSync(path.join(templates, "node.location.conf.template"), "utf8")
    .replace('http://server:${API_SERVER_PORT}', 'http://node_fixture');
  writeFileSync(path.join(dir, "nginx.conf"), `pid /tmp/nginx.pid;
load_module /usr/lib/nginx/modules/ngx_http_js_module.so;
events {}
http {
  access_log off;
  client_body_temp_path /tmp/body;
  proxy_temp_path /tmp/proxy;
  fastcgi_temp_path /tmp/fastcgi;
  uwsgi_temp_path /tmp/uwsgi;
  scgi_temp_path /tmp/scgi;
  upstream writer_fixture { server ${port ? "host.docker.internal:" + (port + 2) : "unix:/run/test/writer.sock"}; }
  upstream node_fixture { server ${port ? "host.docker.internal:" + (port + 1) : "unix:/run/test/node.sock"}; }
  ${classify}
  server {
    listen ${port ? "8080" : "unix:/run/test/proxy.sock"};
    set $polis_api_target writer_fixture;
    set $polis_api_vote_target writer_fixture;
    set $polis_api_plain 1;
    ${vote}
    ${fallback}
  }
}`);
  container = execFileSync("docker", ["run", "--detach",
    ...(port ? ["--publish", `127.0.0.1:${port}:8080`] : ["--network", "none"]),
    "--user", `${process.getuid()}:${process.getgid()}`, "--volume", `${dir}:/run/test`,
    "--entrypoint", "nginx", "nginx:1.30.7-alpine", "-c", "/run/test/nginx.conf",
    "-g", "daemon off; master_process off;"], { encoding: "utf8" }).trim();
  for (let i = 0; ; i++) {
    const probe = port ? net.connect(port, "127.0.0.1") : net.connect(socket("proxy"));
    try { await once(probe, "connect"); break; }
    catch (err) { if (i === 99) throw err; await setTimeout(20); }
    finally { probe.destroy(); }
  }
  if (port) {
    bridge.listen(socket("proxy"));
    await once(bridge, "listening");
  }
  const test = "post_votes::tests::first_contact::unlisted_exit_revocation_counts_final_handbacks";
  process.env.POLIS_TEST_UNLISTED_PROXY_DIR = dir;
  const child = spawn("cargo", ["test", "--locked", "-p", "polis-api", "--features", "db-tests",
    "--bin", "polis-api", test, "--", "--exact"], {
    stdio: "inherit",
  });
  assert.equal((await once(child, "exit"))[0], 0);
  assert.equal(checks, 2);
  assert.deepEqual(calls, [["POST", "/api/v3/votes"], ["POST", "/api/v3/votes"]]);
} finally {
  if (container) execFileSync("docker", ["rm", "-f", container], { stdio: "ignore" });
  if (port) bridge.close();
  node.close();
  writer.close();
  rmSync(dir, { recursive: true, force: true });
}
