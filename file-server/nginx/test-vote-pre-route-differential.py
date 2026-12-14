#!/usr/bin/env python3
'''Cross-engine differential conformance test: nginx vote-pre-route.js vs Rust
post_votes::request_identity() / request_reasoned() / Conversations / auth.

Generates a deterministic corpus of 200+ raw HTTP POST /api/v3/votes inputs from
both sides (valid listed/unlisted/first-contact inputs, prototype-pollution keys
and MIME types, BOM & UTF-8 edge cases, surrogate pairing edges, JSON number
syntax/overflow/underflow edges, nesting depth edges, duplicate & escaped keys,
size boundaries, header/query/encoding/xid/Authorization permutations) and runs
every single case through:
  1. Real Rust `post_votes::pre_route_tests::evaluate_pre_route_differential_corpus`
     calling `request_identity`, `request_reasoned`, `Conversations::parse`, and
     the Bearer credential-presence check; AND
  2. Real `nginx:1.30.7-alpine` running `file-server/nginx/vote-pre-route.js`.

Enforces two invariants across all cases:
  - SAFETY (0 exceptions): whenever nginx forwards a request to polis-api-writers
    (:5103), Rust MUST accept it (`rust_ok == True`). No request that Rust's
    parser or list/credential pre-check declines may ever reach a failing writer.
  - LIVENESS (0 exceptions): every canonical valid listed request (`expect_writer`)
    MUST be forwarded to polis-api-writers by nginx AND accepted by Rust.
'''
import base64
import json
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[2]

NGINX_DRIVER = r'''
import base64
import http.client
import http.server
import json
import os
import socket
import sys
import threading
import time

PORT_PROXY = 80
PORT_NODE = 5000
PORT_WRITER = 5103
PORT_CPA = 4321

seen = []


class Stub(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def _read_body(self):
        te = self.headers.get("Transfer-Encoding", "")
        if "chunked" in te.lower():
            out = bytearray()
            while True:
                line = self.rfile.readline()
                size = int(line.strip().split(b";", 1)[0], 16)
                if size == 0:
                    self.rfile.readline()
                    break
                out.extend(self.rfile.read(size))
                self.rfile.readline()
            return bytes(out)
        n = int(self.headers.get("Content-Length", "0") or "0")
        return self.rfile.read(n) if n else b""

    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Length", "2")
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(b"ok")

    def do_POST(self):
        body = self._read_body()
        who = "writer" if self.server.server_port == PORT_WRITER else "node"
        seen.append(who)
        self.send_response(200)
        self.send_header("X-Target", who)
        self.send_header("Content-Length", "2")
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(b"ok")


class Reusable(http.server.ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True


for p in (PORT_NODE, PORT_WRITER, PORT_CPA):
    srv = Reusable(("127.0.0.1", p), Stub)
    threading.Thread(target=srv.serve_forever, daemon=True).start()


def send_raw(method, target, headers, body):
    has_cl = any(k.lower() == "content-length" for k, _ in headers)
    has_te = any(k.lower() == "transfer-encoding" for k, _ in headers)
    lines = [f"{method} {target} HTTP/1.1", "Host: localhost", "Connection: close"]
    for k, v in headers:
        lines.append(f"{k}: {v}")
    if not has_cl and not has_te:
        lines.append(f"Content-Length: {len(body)}")
    wire = ("\r\n".join(lines) + "\r\n\r\n").encode("latin-1") + body
    with socket.create_connection(("127.0.0.1", PORT_PROXY), timeout=10.0) as sock:
        sock.settimeout(10.0)
        sock.sendall(wire)
        resp = http.client.HTTPResponse(sock, method=method)
        resp.begin()
        resp.read()
        return resp.status, resp.getheader("X-Target")


for _ in range(80):
    try:
        st, _ = send_raw("GET", "/api/v3/testConnection", [], b"")
        if st == 200:
            break
    except OSError:
        pass
    time.sleep(0.05)
else:
    raise AssertionError("proxy did not become ready")

cases = json.loads(sys.stdin.read())
results = []
for c in cases:
    seen.clear()
    body = base64.b64decode(c["body_b64"])
    st, hdr_target = send_raw(c["method"], c["target"], c["headers"], body)
    if "writer" in seen:
        dest = "writer"
    elif "node" in seen:
        dest = "node"
    else:
        dest = f"nginx:{st}"
    results.append({"id": c["id"], "nginx_dest": dest, "status": st})

sys.stdout.write(json.dumps(results))
sys.stdout.flush()
'''


def build_corpus():
    cases = []
    seen_ids = set()

    def add(
        cid,
        body,
        *,
        method="POST",
        target="/api/v3/votes",
        ct="application/json",
        auth="Bearer fixture-token",
        extra_headers=(),
        list_val="2testA,2testB",
        identity_no_write=True,
        first_contact=False,
        expect_writer=False,
        raw_headers=None,
    ):
        assert cid not in seen_ids, f"duplicate case id: {cid}"
        seen_ids.add(cid)
        if raw_headers is not None:
            headers = list(raw_headers)
        else:
            headers = []
            if ct is not None:
                headers.append(("Content-Type", ct))
            if auth is not None:
                headers.append(("Authorization", auth))
            headers.extend(extra_headers)
        if isinstance(body, str):
            body = body.encode("utf-8")
        cases.append({
            "id": cid,
            "method": method,
            "target": target,
            "headers": headers,
            "body_b64": base64.b64encode(body).decode("ascii"),
            "list": list_val,
            "identity_no_write": identity_no_write,
            "first_contact": first_contact,
            "expect_writer": expect_writer,
        })

    base = b'{"conversation_id":"2testA","tid":3,"vote":0}'

    # --- 1. Canonical valid listed inputs (liveness + safety) ---
    add("valid_listed_basic", base, expect_writer=True)
    add("valid_listed_second_code", b'{"conversation_id":"2testB","tid":0,"vote":0}', expect_writer=True)
    add("valid_listed_all_base_keys",
        b'{"conversation_id":"2testA","tid":3,"vote":0,"starred":false,"high_priority":true,"lang":"en","pid":42,"agid":7}',
        expect_writer=True)
    add("valid_listed_charset_lower", base, ct="application/json; charset=utf-8", expect_writer=True)
    add("valid_listed_charset_upper", base, ct="application/json; charset=UTF-8", expect_writer=True)
    add("valid_listed_ascii_spaces_cid", b'{"conversation_id":"  2testA  ","tid":3,"vote":0}', expect_writer=True)
    add("valid_listed_unicode_escape_cid", b'{"conversation_id":"\\u0032testA","tid":3,"vote":0}', expect_writer=True)
    add("valid_listed_valid_surrogate_pair_in_lang",
        b'{"conversation_id":"2testA","tid":3,"vote":0,"lang":"\\ud83d\\ude00"}', expect_writer=True)
    add("valid_listed_utf8_emoji_in_lang",
        '{"conversation_id":"2testA","tid":3,"vote":0,"lang":"😀"}'.encode("utf-8"), expect_writer=True)
    add("valid_listed_bom_inside_string_value",
        '{"conversation_id":"2testA","tid":3,"vote":0,"lang":"\ufeff"}'.encode("utf-8"), expect_writer=True)
    add("valid_listed_empty_query_mark", base, target="/api/v3/votes?", expect_writer=True)
    add("valid_listed_with_cookie_and_bearer", base, extra_headers=[("Cookie", "token=ignored")], expect_writer=True)
    add("valid_listed_xid_valid_id_on",
        b'{"conversation_id":"2testA","tid":3,"vote":0,"xid":"ext-42","x_name":"Sam","x_email":"s@e.invalid","x_profile_image_url":"https://e.invalid/a.png"}',
        identity_no_write=True, expect_writer=True)
    add("valid_listed_xid_null_id_on",
        b'{"conversation_id":"2testA","tid":3,"vote":0,"xid":null}',
        identity_no_write=True, expect_writer=True)
    add("valid_listed_xid_999_chars",
        ('{"conversation_id":"2testA","tid":3,"vote":0,"xid":"' + 'x' * 999 + '"}').encode(),
        identity_no_write=True, expect_writer=True)
    add("valid_listed_9999_bytes",
        b'{"conversation_id":"2testA","lang":"' + b'a' * (9999 - 38) + b'"}', expect_writer=True)
    add("valid_listed_first_contact_on_tokenless",
        base, auth=None, identity_no_write=True, first_contact=True, expect_writer=True)
    add("valid_listed_first_contact_on_bearer",
        base, identity_no_write=True, first_contact=True, expect_writer=True)
    add("valid_listed_identity_off_basic",
        base, identity_no_write=False, first_contact=False, expect_writer=True)
    add("valid_listed_rfc8259_whitespace",
        b' \t\r\n{\n\t"conversation_id" : "2testA" , "tid" : 3 , "vote" : 0 }\r\n ', expect_writer=True)
    add("valid_listed_nested_object_in_pid",
        b'{"conversation_id":"2testA","tid":3,"vote":0,"pid":{"a":[1,true,false,null,"ok"]}}', expect_writer=True)
    add("valid_listed_100_char_code",
        ('{"conversation_id":"' + 'A' * 100 + '","tid":0,"vote":0}').encode(),
        list_val='A' * 100, expect_writer=True)
    add("valid_listed_json_escapes",
        b'{"conversation_id":"2testA","tid":3,"vote":0,"lang":"\\"\\\\\\/\\b\\f\\n\\r\\t\\u0041"}',
        expect_writer=True)
    add("valid_listed_token_4096",
        base, auth="Bearer " + "t" * 4096, expect_writer=True)
    add("token_16384_nginx_header_limit",
        base, auth="Bearer " + "t" * 16384, expect_writer=False)

    # --- 2. All 5 reviewer parser disagreements ---
    add("rev_1_proto_key_constructor", b'{"conversation_id":"2testA","tid":3,"vote":0,"constructor":"x"}')
    add("rev_2_proto_content_type_constructor", base, ct="constructor")
    add("rev_3_utf8_bom_prefix", b'\xef\xbb\xbf' + base)
    add("rev_4_escaped_lone_surrogate_pid", b'{"conversation_id":"2testA","tid":3,"vote":0,"pid":"\\ud800"}')
    add("rev_5_overflowing_number_1e500", b'{"conversation_id":"2testA","tid":3,"vote":0,"agid":1e500}')

    # --- 3. Prototype-pollution sweep across keys, Content-Type, and conversation_id ---
    proto_names = [
        "constructor", "__proto__", "prototype", "toString", "valueOf",
        "hasOwnProperty", "isPrototypeOf", "propertyIsEnumerable", "toLocaleString",
        "__defineGetter__", "__defineSetter__",
    ]
    for name in proto_names:
        add(f"proto_key_{name}", f'{{"conversation_id":"2testA","tid":3,"vote":0,"{name}":"x"}}')
        add(f"proto_ct_{name}", base, ct=name)
        add(f"proto_cid_{name}", f'{{"conversation_id":"{name}","tid":3,"vote":0}}')

    # --- 4. UTF-8, BOM, control chars, and whitespace sweep ---
    add("bom_double", b'\xef\xbb\xbf\xef\xbb\xbf' + base)
    add("bom_after_space", b' \xef\xbb\xbf' + base)
    add("utf8_invalid_ff", b'{"conversation_id":"2testA","lang":"\xff"}')
    add("utf8_invalid_fe", b'{"conversation_id":"2testA","lang":"\xfe"}')
    add("utf8_overlong_slash", b'{"conversation_id":"2testA","lang":"\xc0\xaf"}')
    add("utf8_truncated_3byte", b'{"conversation_id":"2testA","lang":"\xe2\x82"}')
    add("utf8_raw_surrogate_ed_a0_80", b'{"conversation_id":"2testA","lang":"\xed\xa0\x80"}')
    add("raw_nul_in_string", b'{"conversation_id":"2testA","lang":"\x00"}')
    add("raw_tab_in_string", b'{"conversation_id":"2testA","lang":"\t"}')
    add("raw_lf_in_string", b'{"conversation_id":"2testA","lang":"\n"}')
    add("raw_cr_in_string", b'{"conversation_id":"2testA","lang":"\r"}')
    add("raw_ctrl_0x1f_in_string", b'{"conversation_id":"2testA","lang":"\x1f"}')
    add("escaped_nul_valid", b'{"conversation_id":"2testA","lang":"\\u0000"}', expect_writer=True)
    add("non_rfc_ws_vtab", b'\x0b' + base)
    add("non_rfc_ws_ff", b'\x0c' + base)
    add("non_rfc_ws_nbsp", '\u00a0'.encode("utf-8") + base)
    add("non_rfc_ws_lsep", '\u2028'.encode("utf-8") + base)

    # --- 5. Surrogate pair & escape sweep ---
    surrogate_cases = [
        ("surr_high_d800", r'\ud800'),
        ("surr_high_dbff", r'\udbff'),
        ("surr_low_dc00", r'\udc00'),
        ("surr_low_dfff", r'\udfff'),
        ("surr_reversed", r'\udc00\ud800'),
        ("surr_high_then_ascii", r'\ud800a'),
        ("surr_high_then_non_low", r'\ud800\u0041'),
        ("surr_high_then_high", r'\ud800\ud800'),
        ("surr_high_then_high_low", r'\ud800\ud83d\ude00'),
        ("surr_valid_pair_then_lone_low", r'\ud83d\ude00\udc00'),
        ("surr_bad_hex", r'\u123g'),
        ("surr_short_hex", r'\u123'),
        ("bad_escape_a", r'\a'),
        ("bad_escape_single_quote", r"\'"),
    ]
    for label, esc in surrogate_cases:
        add(f"str_pid_{label}", f'{{"conversation_id":"2testA","tid":3,"vote":0,"pid":"{esc}"}}')
        add(f"str_nested_{label}", f'{{"conversation_id":"2testA","pid":["{esc}"]}}')
    add("str_key_lone_surr", r'{"conversation_id":"2testA","\ud800":1}')
    add("str_xid_lone_surr", r'{"conversation_id":"2testA","xid":"\ud800"}')

    # --- 6. JSON number syntax, range, overflow & underflow sweep ---
    number_cases = [
        ("zero", "0", True),
        ("neg_zero", "-0", True),
        ("int_pos", "42", True),
        ("int_neg", "-42", True),
        ("max_safe_int", "9007199254740991", True),
        ("above_safe_int", "9007199254740993", True),
        ("i64_max", "9223372036854775807", True),
        ("i64_min", "-9223372036854775808", True),
        ("u64_max", "18446744073709551615", True),
        ("u64_max_plus_1", "18446744073709551616", True),
        ("float_basic", "3.14159", True),
        ("float_exp_pos", "1.5e20", True),
        ("float_exp_neg", "1.5e-20", True),
        ("float_exp_1e100", "1e100", True),
        ("float_exp_1e300", "1e300", True),
        ("float_exp_1e_neg300", "1e-300", True),
        # Boundary & out-of-range numbers (must NEVER cause unsafe forward!)
        ("float_1e308", "1e308", False),
        ("float_max_f64", "1.7976931348623157e308", False),
        ("float_overflow_f64", "1.7976931348623159e308", False),
        ("float_1e309", "1e309", False),
        ("float_1e500", "1e500", False),
        ("float_neg_1e500", "-1e500", False),
        ("float_1e_neg324", "1e-324", False),
        ("float_1e_neg400", "1e-400", False),
        ("float_1e_neg9999999999", "1e-9999999999", False),
        ("int_320_digits", "9" * 320, False),
        ("int_70_digits", "1" + "0" * 69, False),
        # Invalid JSON number syntax
        ("leading_zero", "01", False),
        ("neg_leading_zero", "-01", False),
        ("leading_plus", "+1", False),
        ("leading_dot", ".5", False),
        ("trailing_dot", "1.", False),
        ("bare_minus", "-", False),
        ("empty_exp", "1e", False),
        ("empty_exp_plus", "1e+", False),
        ("nan_lit", "NaN", False),
        ("inf_lit", "Infinity", False),
        ("hex_lit", "0x10", False),
    ]
    for label, num_raw, is_valid_liveness in number_cases:
        add(
            f"num_{label}",
            f'{{"conversation_id":"2testA","tid":3,"vote":0,"agid":{num_raw}}}',
            expect_writer=is_valid_liveness,
        )

    # --- 7. Nesting depth & JSON structure sweep ---
    for depth in (5, 16, 32, 63, 64, 65, 127, 128, 129, 140):
        add(
            f"depth_arr_{depth}",
            '{"conversation_id":"2testA","pid":' + '[' * depth + '0' + ']' * depth + '}',
            expect_writer=(depth <= 16),
        )
        add(
            f"depth_obj_{depth}",
            '{"conversation_id":"2testA","pid":' + '{"a":' * depth + '0' + '}' * depth + '}',
            expect_writer=(depth <= 16),
        )
    add("struct_trailing_comma_obj", b'{"conversation_id":"2testA",}')
    add("struct_trailing_comma_arr", b'{"conversation_id":"2testA","pid":[1,]}')
    add("struct_single_quotes", b"{'conversation_id':'2testA'}")
    add("struct_comment", b'/*hi*/{"conversation_id":"2testA"}')
    add("struct_trailing_garbage", b'{"conversation_id":"2testA"}{}')
    add("struct_empty_obj", b'{}')
    add("struct_array", b'["2testA"]')
    add("struct_string", b'"2testA"')
    add("struct_null", b'null')
    add("struct_true", b'true')
    add("struct_number", b'123')
    add("struct_truncated", b'{"conversation_id":"2testA"')
    add("dup_top_unlisted_then_listed", b'{"conversation_id":"2other","conversation_id":"2testA"}')
    add("dup_top_listed_then_unlisted", b'{"conversation_id":"2testA","conversation_id":"2other"}')
    add("dup_top_escaped_key", b'{"conversation_id":"2testA","conversation\\u005fid":"2testA"}')
    add("dup_top_tid", b'{"conversation_id":"2testA","tid":1,"tid":2}')
    add("dup_nested_obj_key", b'{"conversation_id":"2testA","pid":{"k":1,"k":2}}')

    # --- 8. Size, Content-Type, Query, Encoding, Method, Header sweep ---
    add("size_10000", b'{"conversation_id":"2testA","lang":"' + b'a' * (10000 - 38) + b'"}')
    add("size_empty", b"")
    for idx, bad_ct in enumerate([
        None,
        "",
        "APPLICATION/JSON",
        "application/json ",
        " application/json",
        "application/json;charset=utf-8",
        "application/json; charset=utf-8; extra=1",
        "application/json; charset=latin1",
        "application/x-www-form-urlencoded",
        "text/plain",
    ]):
        add(f"bad_ct_{idx}", base, ct=bad_ct)
    add("dup_ct_headers", base, raw_headers=[
        ("Content-Type", "application/json"),
        ("Content-Type", "application/json"),
        ("Authorization", "Bearer fixture-token"),
    ])
    add("query_nonempty", base, target="/api/v3/votes?a=1")
    add("content_encoding_gzip", base, extra_headers=[("Content-Encoding", "gzip")])
    add("content_encoding_identity", base, extra_headers=[("Content-Encoding", "identity")])
    add("unknown_key_weight", b'{"conversation_id":"2testA","tid":3,"vote":0,"weight":0}')
    add("unknown_key_extra", b'{"conversation_id":"2testA","tid":3,"vote":0,"extra":1}')

    # --- 9. conversation_id, xid, identity_no_write, first_contact, Authorization sweep ---
    add("cid_unlisted", b'{"conversation_id":"2other","tid":3,"vote":0}')
    add("cid_case_mismatch", b'{"conversation_id":"2TESTA","tid":3,"vote":0}')
    add("cid_empty_list", base, list_val="")
    add("cid_missing", b'{"tid":3,"vote":0}')
    add("cid_null", b'{"conversation_id":null,"tid":3,"vote":0}')
    add("cid_num", b'{"conversation_id":123,"tid":3,"vote":0}')
    add("cid_empty_str", b'{"conversation_id":"","tid":3,"vote":0}')
    add("cid_spaces_only", b'{"conversation_id":"   ","tid":3,"vote":0}')
    add("cid_tab_padded", b'{"conversation_id":"\\t2testA","tid":3,"vote":0}')
    add("cid_non_alnum", b'{"conversation_id":"2test-A","tid":3,"vote":0}')
    add("cid_101_chars", ('{"conversation_id":"' + 'A' * 101 + '"}').encode(), list_val='A' * 100)
    add("cid_101_chars_with_space", ('{"conversation_id":" ' + 'A' * 100 + '"}').encode(), list_val='A' * 100)

    add("xid_when_identity_off", b'{"conversation_id":"2testA","xid":"u1"}', identity_no_write=False)
    add("x_name_when_identity_off", b'{"conversation_id":"2testA","x_name":"Sam"}', identity_no_write=False)
    add("xid_empty_str", b'{"conversation_id":"2testA","xid":""}', identity_no_write=True)
    add("xid_spaces_only", b'{"conversation_id":"2testA","xid":"   "}', identity_no_write=True)
    add("xid_nbsp_only", b'{"conversation_id":"2testA","xid":"\\u00a0\\u3000"}', identity_no_write=True)
    add("xid_bom_only", b'{"conversation_id":"2testA","xid":"\\ufeff"}', identity_no_write=True)
    add("xid_1000_chars", ('{"conversation_id":"2testA","xid":"' + 'x' * 1000 + '"}').encode(), identity_no_write=True)
    add("xid_num", b'{"conversation_id":"2testA","xid":99}', identity_no_write=True)
    add("xid_bool", b'{"conversation_id":"2testA","xid":true}', identity_no_write=True)
    add("xid_obj", b'{"conversation_id":"2testA","xid":{}}', identity_no_write=True)

    add("auth_none_fc_off", base, auth=None, first_contact=False)
    add("auth_cookie_only_fc_off", base, auth=None, extra_headers=[("Cookie", "token=abc")], first_contact=False)
    add("auth_lowercase_bearer", base, auth="bearer fixture-token", first_contact=False)
    add("auth_empty_bearer", base, auth="Bearer ", first_contact=False)
    add("auth_basic", base, auth="Basic dXNlcjpwYXNz", first_contact=False)
    add("auth_token_16385_too_long", base, auth="Bearer " + "t" * 16385, first_contact=False)
    add("auth_none_with_xid_fc_on", b'{"conversation_id":"2testA","xid":"u1"}',
        auth=None, identity_no_write=True, first_contact=True)
    add("auth_none_unlisted_fc_on", b'{"conversation_id":"2other"}',
        auth=None, identity_no_write=True, first_contact=True)
    add("auth_lowercase_bearer_fc_on", base, auth="bearer fixture-token",
        identity_no_write=True, first_contact=True)

    return cases


def run(cmd, *, input_text=None, env=None, check=True):
    return subprocess.run(cmd, input=input_text, env=env, check=check, capture_output=True, text=True)


def run_rust_corpus(cases, tmp_dir):
    in_path = tmp_dir / "corpus-in.json"
    out_path = tmp_dir / "corpus-out.json"
    in_path.write_text(json.dumps(cases))
    env = dict(os.environ)
    env["POLIS_PRE_ROUTE_CORPUS_IN"] = str(in_path)
    env["POLIS_PRE_ROUTE_CORPUS_OUT"] = str(out_path)
    cmd = [
        "cargo", "test",
        "--manifest-path", str(ROOT / "queue-rs/Cargo.toml"),
        "--offline", "--locked",
        "-p", "polis-api", "--bin", "polis-api",
        "post_votes::pre_route_tests::evaluate_pre_route_differential_corpus",
        "--", "--exact", "--nocapture",
    ]
    proc = run(cmd, env=env, check=False)
    if proc.returncode != 0:
        sys.stderr.write(proc.stdout + proc.stderr)
        raise AssertionError(f"Rust differential evaluator failed with exit {proc.returncode}")
    verdicts = json.loads(out_path.read_text())
    return {v["id"]: (v["rust_ok"], v["reason"]) for v in verdicts}


def run_nginx_corpus(cases, image, py_image, prefix):
    # Group cases by (list, identity_no_write, first_contact) so each config launches one nginx container.
    groups = {}
    for c in cases:
        key = (c["list"], c["identity_no_write"], c["first_contact"])
        groups.setdefault(key, []).append(c)

    results = {}
    for idx, ((list_val, id_on, fc_on), group_cases) in enumerate(groups.items()):
        name = f"{prefix}-g{idx}"
        run(["docker", "rm", "-f", name], check=False)
        run([
            "docker", "run", "-d", "--rm", "--name", name, "--network", "none",
            "--add-host", "server:127.0.0.1",
            "--add-host", "client-participation-alpha:127.0.0.1",
            "--add-host", "file-server:127.0.0.1",
            "-e", "API_SERVER_PORT=5000",
            "-e", "STATIC_FILES_PORT=8080",
            "-e", "RUST_API_ROUTES=postVotes",
            "-e", "RUST_API_UPSTREAM=127.0.0.1:5100",
            "-e", "RUST_API_WRITERS_UPSTREAM=127.0.0.1:5103",
            "-e", "RUST_API_RESOLVER=127.0.0.1",
            "-e", f"POLIS_API_POST_VOTES_CONVERSATIONS={list_val}",
            "-e", f"POLIS_API_POST_VOTES_IDENTITY_NO_WRITE={'1' if id_on else '0'}",
            "-e", f"POLIS_API_POST_VOTES_FIRST_CONTACT={'1' if fc_on else '0'}",
            image,
        ])
        try:
            proc = subprocess.run(
                [
                    "docker", "run", "-i", "--rm",
                    "--network", f"container:{name}",
                    py_image, "python3", "-u", "-I", "-c", NGINX_DRIVER,
                ],
                input=json.dumps(group_cases),
                text=True,
                capture_output=True,
                timeout=120,
            )
            if proc.returncode != 0:
                logs = run(["docker", "logs", name], check=False)
                sys.stderr.write(proc.stderr + "\n--- nginx logs ---\n" + logs.stdout + logs.stderr)
                raise AssertionError(f"nginx group {idx} failed with exit {proc.returncode}")
            for row in json.loads(proc.stdout):
                results[row["id"]] = (row["nginx_dest"], row["status"])
        finally:
            run(["docker", "stop", "-t", "1", name], check=False)
    return results


def main():
    cases = build_corpus()
    prefix = os.environ.get("PRE_ROUTE_DIFF_PREFIX") or f"vpr-diff-{os.getpid()}-{random.randint(1000, 9999)}"
    py_image = os.environ.get("PRE_ROUTE_PY_IMAGE", "python:3.12-alpine")
    image = os.environ.get("NGINX_TEST_IMAGE")
    own_image = image is None
    if own_image:
        image = f"{prefix}-nginx:local"
        run(["docker", "build", "-q", "-t", image,
             "-f", str(ROOT / "file-server/nginx.Dockerfile"),
             str(ROOT / "file-server")])
    try:
        with tempfile.TemporaryDirectory(prefix="vote-pre-route-diff-") as tmp:
            rust_map = run_rust_corpus(cases, Path(tmp))
            nginx_map = run_nginx_corpus(cases, image, py_image, prefix)

        unsafe = []
        liveness_fail = []
        counts = {"writer": 0, "node": 0, "nginx_err": 0, "rust_ok": 0, "rust_handback": 0, "conservative_to_node": 0}
        for c in cases:
            cid = c["id"]
            rust_ok, rust_reason = rust_map[cid]
            nginx_dest, nginx_status = nginx_map[cid]
            counts["rust_ok" if rust_ok else "rust_handback"] += 1
            if nginx_dest == "writer":
                counts["writer"] += 1
                if not rust_ok:
                    unsafe.append((cid, nginx_dest, rust_reason))
            elif nginx_dest == "node":
                counts["node"] += 1
                if rust_ok:
                    counts["conservative_to_node"] += 1
            else:
                counts["nginx_err"] += 1

            if c["expect_writer"]:
                if nginx_dest != "writer" or not rust_ok:
                    liveness_fail.append((cid, nginx_dest, nginx_status, rust_ok, rust_reason))

        print(
            f"differential corpus: total={len(cases)} "
            f"rust_ok={counts['rust_ok']} rust_handback={counts['rust_handback']} "
            f"nginx_writer={counts['writer']} nginx_node={counts['node']} nginx_err={counts['nginx_err']} "
            f"conservative_to_node={counts['conservative_to_node']} "
            f"unsafe_disagreements={len(unsafe)} liveness_failures={len(liveness_fail)}",
            flush=True,
        )
        if unsafe:
            print("UNSAFE DISAGREEMENTS (nginx forwarded to writer, Rust declined):", file=sys.stderr)
            for cid, dest, reason in unsafe:
                print(f"  - {cid}: nginx={dest} rust={reason}", file=sys.stderr)
        if liveness_fail:
            print("LIVENESS FAILURES (valid listed case did not reach writer+ok):", file=sys.stderr)
            for row in liveness_fail:
                print(f"  - {row}", file=sys.stderr)
        if unsafe or liveness_fail:
            sys.exit(1)
        print(f"PASS: cross-engine differential conformance ({len(cases)} cases, 0 unsafe disagreements)", flush=True)
    finally:
        if own_image:
            run(["docker", "rmi", "-f", image], check=False)


if __name__ == "__main__":
    main()
