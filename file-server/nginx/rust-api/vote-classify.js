// Both calls carry exactly the same buffered HTTP message. Keep the original
// nginx request intact for Node. Never decode the body here.
//
// Source trust comes from the configured writers upstream reached through the
// fixed loopback relay (127.0.0.1:5191/classify): any peer that sees the
// envelope bytes can compute their SHA-256 digest, so the digest binds a reply
// to this exact request and prevents mix-ups or stale replies rather than
// authenticating an untrusted sender.
import crypto from 'crypto';

function requestBytes(r) {
    return envelope(r, r.variables.polis_vote_config);
}

function envelope(r, config) {
    const v = r.variables;
    let head = v.request_id + config +
        r.method + ' ' + v.request_uri + ' HTTP/1.0\r\n' +
        'Host: ' + v.host + '\r\nConnection: close\r\nX-Forwarded-Proto: ' + v.scheme + '\r\n';
    const headers = r.rawHeadersIn;
    for (let i = 0; i < headers.length; ++i) {
        const pair = headers[i];
        const name = pair[0], value = pair[1];
        if (!/^(host|connection|x-forwarded-proto)$/i.test(name)) {
            head += name + ': ' + value + '\r\n';
        }
    }
    // Valid UTF-8 header values round-trip cleanly; reject only strings that
    // may have undergone UTF-8 replacement so raw non-UTF-8 bytes go to Node.
    if (head.indexOf('\ufffd') !== -1) throw Error('header encoding');
    return Buffer.concat([Buffer.from(head + '\r\n'), r.requestBuffer]);
}

const REVOKED_BODY = '{"error":"polis_err_treevite_session_revoked","message":"polis_err_treevite_session_revoked","status":401}';

const REFUSAL_HEADERS = [
    'Access-Control-Allow-Origin',
    'Access-Control-Allow-Credentials',
    'Access-Control-Allow-Methods',
    'Access-Control-Allow-Headers',
    'Vary',
    'X-Powered-By',
    'ETag',
];

async function choose(r) {
    let target = '@polis_node_api';
    try {
        const start = Date.now();
        const bytes = requestBytes(r);
        const digest = crypto.createHash('sha256').update(bytes).digest('hex');
        const expectedYes = 'yes-v1 ' + digest;
        const expectedRefuse = 'refuse-v1 ' + digest;
        const reply = await ngx.fetch('http://127.0.0.1:5191/classify', {
            method: 'POST', body: bytes, max_response_body_size: 512
        });
        const cleanHeaders = clean(reply);
        // A valid 401 refusal arriving inside the relay/fetch timeouts is
        // honoured even past the 10 ms yes bound and always emits the canonical
        // revocation payload regardless of damaged response body bytes.
        if (reply.status === 401 && cleanHeaders &&
            reply.headers.get('X-Polis-Vote-Classify') === expectedRefuse) {
            await reply.text();
            revoked(r, reply);
            return;
        }
        const gen = reply.headers.get('X-Polis-Vote-Writer-Gen');
        if (reply.status === 200 && reply.headers.get('Content-Length') === '71' &&
            cleanHeaders && gen && /^[0-9a-f]{64}$/.test(gen) &&
            await reply.text() === expectedYes &&
            Date.now() - start < 10) {
            r.rawVariables.polis_vote_envelope = bytes;
            r.variables.polis_vote_gen = gen;
            target = '@polis_api_vote_write';
        } else if (reply.status !== 204) {
            // Log only the fixed status category, never request or response data.
            r.warn('vote classify fallback: status ' + reply.status);
        }
    } catch (err) {
        // Log only the fixed error name, never request or response data.
        r.warn('vote classify fallback: ' + (err && err.name ? err.name : 'error'));
    }
    r.internalRedirect(target);
}

function revoked(r, reply) {
    r.headersOut['Content-Type'] = 'application/json; charset=utf-8';
    for (let i = 0; i < REFUSAL_HEADERS.length; ++i) {
        const name = REFUSAL_HEADERS[i];
        const val = reply.headers.get(name);
        if (val) r.headersOut[name] = val;
    }
    r.return(401, REVOKED_BODY);
}

function clean(reply) {
    return !reply.headers.has('X-Accel-Redirect') &&
            !reply.headers.has('Location') &&
            !reply.headers.has('Content-Encoding') &&
            !reply.headers.has('Transfer-Encoding');
}

// A comment has its own list and generation-bound answer. No other reply
// can change the original request or send it to the writer.
async function chooseComment(r) {
    let target = '@polis_node_api';
    try {
        const start = Date.now();
        const bytes = envelope(r, r.variables.polis_comment_config);
        const reply = await ngx.fetch('http://127.0.0.1:5192/classify', {
            method: 'POST', body: bytes, max_response_body_size: 512
        });
        // Only a refusal bound to this exact request ends it. As with
        // votes, the deadline for a yes does not invalidate a refusal.
        if (reply.status === 401 && clean(reply) &&
            reply.headers.get('X-Polis-Comment-Classify') ===
                'refuse-v1 ' + crypto.createHash('sha256').update(bytes).digest('hex')) {
            await reply.text();
            revoked(r, reply);
            return;
        }
        const gen = reply.headers.get('X-Polis-Comment-Writer-Gen');
        if (reply.status === 200 && clean(reply) &&
            reply.headers.get('Content-Length') === '71' &&
            gen && /^[0-9a-f]{64}$/.test(gen)) {
            const digest = crypto.createHash('sha256').update(bytes).update(gen).digest('hex');
            if (await reply.text() === 'yes-v1 ' + digest && Date.now() - start < 10) {
                r.rawVariables.polis_comment_envelope = bytes;
                r.variables.polis_comment_gen = gen;
                target = '@polis_api_comment_write';
            }
        }
    } catch (err) {
        // Never log the message, credentials or comment text.
        r.warn('comment classification unavailable');
    }
    r.internalRedirect(target);
}

export default { choose, chooseComment };
