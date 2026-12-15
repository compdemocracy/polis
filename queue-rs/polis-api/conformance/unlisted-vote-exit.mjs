// Run from queue-rs with the db-tests PostgreSQL fixture available.
// nginx uses the shipping vote location. Its two upstreams are reachable
// only on sockets in this run's private directory (on Linux directly through
// bind-mounted Unix sockets; on non-Linux Docker VMs such as macOS Colima,
// where host Unix sockets cannot cross the VM boundary, through a
// `--network none` stdio bridge to nginx's container-local loopback ports).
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

const useBridge = process.platform !== "linux";
const PROXY_PORT = 18080;
const WRITER_PORT = 18081;
const NODE_PORT = 18082;

// Unix domain socket paths are capped at 104 bytes on macOS (SUN_LEN); fall
// back to /tmp only when the caller's TMPDIR would exceed that kernel limit.
const baseTmp = path.join(tmpdir(), "unlisted-vote-XXXXXX", "proxy.sock").length < 100
  ? tmpdir()
  : "/tmp";
const dir = mkdtempSync(path.join(baseTmp, "unlisted-vote-"));
const socket = name => path.join(dir, name + ".sock");
const calls = [];
const node = http.createServer(async (req, res) => {
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  calls.push([req.method, req.url]);
  res.setHeader("connection", "close");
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

async function waitContainerListen(containerId, port, isClosed = () => false) {
  const hexPort = port.toString(16).toUpperCase().padStart(4, "0");
  for (let i = 0; ; i++) {
    if (isClosed()) return;
    try {
      const tcp = execFileSync("docker", ["exec", containerId, "cat", "/proc/net/tcp"], {
        encoding: "utf8",
        stdio: ["ignore", "pipe", "ignore"],
      });
      if (tcp.split("\n").some(line => line.includes(`:${hexPort} `) && line.includes(" 0A "))) {
        return;
      }
    } catch (err) {
      if (isClosed()) return;
      if (i === 99) throw err;
    }
    if (i === 99) throw new Error(`container port 127.0.0.1:${port} did not start listening`);
    await setTimeout(20);
  }
}

function startReverseBridge(containerId, containerPort, connectHost) {
  let closed = false;
  let active = null;
  let readyPromise = Promise.resolve();

  const arm = () => {
    if (closed) return;
    const child = spawn(
      "docker",
      ["exec", "-i", containerId, "nc", "-l", "-s", "127.0.0.1", "-p", String(containerPort)],
      { stdio: ["pipe", "pipe", "ignore"] },
    );
    active = child;
    let upstream = null;
    child.stdout.on("data", chunk => {
      if (!upstream) {
        upstream = connectHost();
        upstream.on("error", () => child.kill());
        upstream.pipe(child.stdin);
        upstream.on("end", () => child.stdin.end());
      }
      if (!upstream.destroyed) upstream.write(chunk);
    });
    child.stdout.on("end", () => {
      if (upstream && !upstream.destroyed) upstream.end();
    });
    child.on("exit", () => {
      if (upstream && !upstream.destroyed) upstream.destroy();
      if (active === child) active = null;
      if (!closed) arm();
    });
    readyPromise = waitContainerListen(containerId, containerPort, () => closed);
    readyPromise.catch(() => {});
  };

  arm();
  return {
    ready: () => readyPromise,
    close: () => {
      closed = true;
      if (active) active.kill();
    },
  };
}

let container;
let proxyBridge;
let writerBridge;
let nodeBridge;
try {
  const templates = fileURLToPath(new URL("../../../file-server/nginx/rust-api/", import.meta.url));
  const config = createHash("sha256").update("1\n1\n0\n2other\n").digest("hex");
  const classifyJs = readFileSync(path.join(templates, "vote-classify.js"), "utf8");
  const classify = readFileSync(path.join(templates, "vote-classify.conf.template"), "utf8")
    .replace("/etc/nginx/rust-api-templates/", useBridge ? "/tmp/" : "/run/test/")
    .replace('${RUST_API_WRITERS_UPSTREAM}', "writer_fixture")
    .replace('${VOTE_CONFIG}', config);
  const vote = readFileSync(path.join(templates, "postVotes.location.conf.template"), "utf8");
  const fallback = readFileSync(path.join(templates, "node.location.conf.template"), "utf8")
    .replace('http://server:${API_SERVER_PORT}', 'http://node_fixture');

  const nginxConf = `pid /tmp/nginx.pid;
load_module /usr/lib/nginx/modules/ngx_http_js_module.so;
events {}
http {
  access_log off;
  client_body_temp_path /tmp/body;
  proxy_temp_path /tmp/proxy;
  fastcgi_temp_path /tmp/fastcgi;
  uwsgi_temp_path /tmp/uwsgi;
  scgi_temp_path /tmp/scgi;
  upstream writer_fixture { server ${useBridge ? `127.0.0.1:${WRITER_PORT}` : "unix:/run/test/writer.sock"}; }
  upstream node_fixture { server ${useBridge ? `127.0.0.1:${NODE_PORT}` : "unix:/run/test/node.sock"}; }
  ${classify}
  server {
    listen ${useBridge ? `127.0.0.1:${PROXY_PORT}` : "unix:/run/test/proxy.sock"};
    set $polis_api_target writer_fixture;
    set $polis_api_vote_target writer_fixture;
    set $polis_api_plain 1;
    ${vote}
    ${fallback}
  }
}`;

  if (useBridge) {
    await Promise.all([["node", node], ["writer", writer]].map(async ([, server]) => {
      server.listen(0, "127.0.0.1");
      await once(server, "listening");
    }));
    const nodeHostPort = node.address().port;
    const writerHostPort = writer.address().port;

    container = execFileSync("docker", [
      "run", "--detach", "--network", "none",
      "--user", `${process.getuid()}:${process.getgid()}`,
      "-e", `NGINX_CONF=${nginxConf}`, "-e", `CLASSIFY_JS=${classifyJs}`,
      "--entrypoint", "sh", "nginx:1.30.7-alpine", "-c",
      'printf "%s" "$CLASSIFY_JS" > /tmp/vote-classify.js && printf "%s" "$NGINX_CONF" > /tmp/nginx.conf && exec nginx -c /tmp/nginx.conf -g "daemon off; master_process off;"',
    ], { encoding: "utf8" }).trim();

    await waitContainerListen(container, PROXY_PORT);
    writerBridge = startReverseBridge(container, WRITER_PORT, () => net.connect(writerHostPort, "127.0.0.1"));
    nodeBridge = startReverseBridge(container, NODE_PORT, () => net.connect(nodeHostPort, "127.0.0.1"));
    await Promise.all([writerBridge.ready(), nodeBridge.ready()]);

    proxyBridge = net.createServer(client => {
      client.pause();
      Promise.all([writerBridge.ready(), nodeBridge.ready()]).then(() => {
        const fwd = spawn("docker", ["exec", "-i", container, "nc", "127.0.0.1", String(PROXY_PORT)], {
          stdio: ["pipe", "pipe", "ignore"],
        });
        client.on("error", () => fwd.kill());
        fwd.on("error", () => client.destroy());
        fwd.stdin.on("error", () => client.destroy());
        client.pipe(fwd.stdin);
        fwd.stdout.pipe(client);
        fwd.stdout.on("end", () => client.end());
        client.on("end", () => fwd.stdin.end());
        client.resume();
      }).catch(() => client.destroy());
    });
    proxyBridge.listen(socket("proxy"));
    await once(proxyBridge, "listening");
  } else {
    await Promise.all([["node", node], ["writer", writer]].map(async ([name, server]) => {
      server.listen(socket(name));
      await once(server, "listening");
    }));
    writeFileSync(path.join(dir, "vote-classify.js"), classifyJs);
    writeFileSync(path.join(dir, "nginx.conf"), nginxConf);
    container = execFileSync("docker", ["run", "--detach", "--network", "none",
      "--user", `${process.getuid()}:${process.getgid()}`, "--volume", `${dir}:/run/test`,
      "--entrypoint", "nginx", "nginx:1.30.7-alpine", "-c", "/run/test/nginx.conf",
      "-g", "daemon off; master_process off;"], { encoding: "utf8" }).trim();
    for (let i = 0; ; i++) {
      const probe = net.connect(socket("proxy"));
      try { await once(probe, "connect"); break; }
      catch (err) { if (i === 99) throw err; await setTimeout(20); }
      finally { probe.destroy(); }
    }
  }

  const test = "post_votes::tests::first_contact::unlisted_exit_revocation_counts_final_handbacks";
  process.env.POLIS_TEST_UNLISTED_PROXY_DIR = dir;
  const child = spawn("cargo", ["test", "--locked", "-p", "polis-api", "--features", "db-tests",
    "--bin", "polis-api", test, "--", "--exact"], {
    stdio: "inherit",
  });
  assert.equal((await once(child, "exit"))[0], 0);
  assert.equal(checks, 2);
  assert.deepEqual(calls, [["POST", "/api/v3/votes"]]);
} finally {
  if (writerBridge) writerBridge.close();
  if (nodeBridge) nodeBridge.close();
  if (proxyBridge) proxyBridge.close();
  if (container) execFileSync("docker", ["rm", "-f", container], { stdio: "ignore" });
  node.close();
  writer.close();
  rmSync(dir, { recursive: true, force: true });
}
