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
    // A header that may have undergone character replacement cannot be copied.
    if (/[^\x00-\x7f]/.test(head)) throw Error('header encoding');
    return Buffer.concat([Buffer.from(head + '\r\n'), r.requestBuffer]);
}

async function choose(r) {
    let target = '@polis_node_api';
    try {
        const start = Date.now();
        const bytes = requestBytes(r);
        const expected = 'yes-v1 ' + crypto.createHash('sha256').update(bytes).digest('hex');
        const reply = await ngx.fetch('http://127.0.0.1:5191/classify', {
            method: 'POST', body: bytes, max_response_body_size: 71
        });
        if (reply.status === 200 && reply.headers.get('Content-Length') === '71' &&
            !reply.headers.has('X-Accel-Redirect') && !reply.headers.has('Location') &&
            !reply.headers.has('Content-Encoding') && !reply.headers.has('Transfer-Encoding') && await reply.text() === expected &&
            Date.now() - start < 10) {
            r.rawVariables.polis_vote_packet = bytes;
            target = '@polis_api_vote_write';
        }
    } catch (_) {
        // No decision. Do not log request or response data.
    }
    r.internalRedirect(target);
}

export default { choose };
