// Both private calls carry exactly the same buffered HTTP message. Keep the
// original nginx request intact for Node. Never decode the body here.
import crypto from 'crypto';

function requestBytes(r) {
    const v = r.variables;
    let head = v.request_id + v.polis_vote_config +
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

const REFUSAL_HEADERS = [
    'Content-Type',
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
        const cleanHeaders = !reply.headers.has('X-Accel-Redirect') &&
            !reply.headers.has('Location') &&
            !reply.headers.has('Content-Encoding') &&
            !reply.headers.has('Transfer-Encoding');
        if (reply.status === 401 && cleanHeaders &&
            reply.headers.get('X-Polis-Vote-Classify') === expectedRefuse) {
            const body = await reply.text();
            for (let i = 0; i < REFUSAL_HEADERS.length; ++i) {
                const name = REFUSAL_HEADERS[i];
                const val = reply.headers.get(name);
                if (val) r.headersOut[name] = val;
            }
            r.return(401, body);
            return;
        }
        if (reply.status === 200 && reply.headers.get('Content-Length') === '71' &&
            cleanHeaders && await reply.text() === expectedYes &&
            Date.now() - start < 10) {
            r.rawVariables.polis_vote_envelope = bytes;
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

export default { choose };
